//! `world!`: a block of related rows, written as nested `create!` literals with repeat counts and
//! bindings, that expands to factory calls.
//!
//! Each literal becomes its model's factory, or the factory expression it starts from, with its
//! fields set in a `state` closure, or a `sequence` closure for a repeat. A repeat inside a row
//! becomes `has(Model::relation, factory.count(n))`, with `n` drawn for each parent row, and every
//! statement recycles the models that the statements before it bound.

use proc_macro2::{Delimiter, Group, Span, TokenStream, TokenTree};
use quote::{format_ident, quote, quote_spanned};
use syn::{Expr, Ident, Path};

/// `User { name: "Taylor" }`, or `User::factory().unverified() { name: "Abigail" }`.
struct Literal {
    /// The factory that each row starts from, such as `User::factory()`.
    factory: TokenStream,
    model: Path,
    fields: Vec<Field>,
}

struct Field {
    ident: Ident,
    value: Value,
}

enum Value {
    /// A column's value, a model to use as a parent, or an expression that picks one.
    Expr(Vec<TokenTree>),
    /// `title`, for `title: title`.
    Shorthand,
    /// `owner: User { .. }`, a parent to create for each row.
    Parent(Literal),
    /// `tasks: [Task { .. }; 5..=12]`, children to create for each row.
    Repeat(Literal, Count),
    /// `tags: [Tag { .. }, fake.pick_many(&tags, 0..=3)]`, related rows to create or attach.
    Related(Vec<Related>),
}

enum Related {
    Create(Literal),
    Attach(Vec<TokenTree>),
}

/// A repeat's count: a number, or a range to draw from, such as `0..=4`.
struct Count {
    tokens: TokenStream,
    range: bool,
}

/// What a statement creates.
enum Rows {
    One(Literal),
    Repeat(Literal, Count),
    List(Vec<Literal>),
}

enum Statement {
    Bind(Ident, Rows),
    /// `let [owner, member] = [Role { .. }, Role { .. }];`.
    Destructure(Vec<Ident>, Vec<Literal>),
    /// `insert [Comment { .. }; 10_000];`, written in batched inserts with nothing bound.
    Insert(Literal, Count),
    Create(Rows),
}

pub(crate) fn expand(input: TokenStream) -> syn::Result<TokenStream> {
    let tokens: Vec<TokenTree> = input.into_iter().collect();
    let statements = split(&tokens, ';')
        .into_iter()
        .filter(|statement| !statement.is_empty())
        .map(|statement| parse_statement(&statement))
        .collect::<syn::Result<Vec<_>>>()?;

    let mut bound: Vec<Ident> = Vec::new();
    let mut body = Vec::new();
    for statement in statements {
        let names: Vec<Ident> = match &statement {
            Statement::Bind(name, _) => vec![name.clone()],
            Statement::Destructure(names, _) => names.clone(),
            Statement::Insert(..) | Statement::Create(_) => Vec::new(),
        };
        match statement {
            Statement::Bind(name, rows) => {
                let rows = create_rows(&rows, &bound);
                body.push(quote!(let #name = #rows;));
            }
            Statement::Destructure(names, literals) => {
                for (name, literal) in names.iter().zip(&literals) {
                    let row = create_one(literal, &bound);
                    body.push(quote!(let #name = #row;));
                }
            }
            Statement::Insert(literal, count) => {
                let many = many(&literal, &count, &bound, true);
                body.push(quote!(#many.insert().await?;));
            }
            Statement::Create(rows) => {
                let rows = create_rows(&rows, &bound);
                body.push(quote!(let _ = #rows;));
            }
        }
        for name in names {
            if let Some(earlier) = bound.iter().find(|earlier| **earlier == name) {
                let mut error = syn::Error::new(
                    name.span(),
                    format!("`{name}` is bound twice; give each binding its own name"),
                );
                error.combine(syn::Error::new(earlier.span(), format!("`{name}` is first bound here")));
                return Err(error);
            }
            bound.push(name);
        }
    }

    let params: Vec<Ident> = (0..bound.len()).map(|index| format_ident!("__T{index}")).collect();

    Ok(quote! {
        ::laravel::db::transaction(async |_| {
            #(#body)*

            /// The models that the block's `let` statements bound.
            #[derive(Debug)]
            struct World<#(#params),*> {
                #(pub #bound: #params,)*
            }

            ::core::result::Result::Ok::<_, ::laravel::Error>(World { #(#bound),* })
        })
    })
}

fn parse_statement(tokens: &[TokenTree]) -> syn::Result<Statement> {
    match tokens {
        [TokenTree::Ident(keyword), rest @ ..] if keyword == "let" => {
            let (pattern, rows) = match rest {
                [pattern, TokenTree::Punct(equals), rows @ ..] if equals.as_char() == '=' && !rows.is_empty() => {
                    (pattern, rows)
                }
                _ => {
                    return Err(syn::Error::new(
                        keyword.span(),
                        "expected a binding, such as `let taylor = User { name: \"Taylor\" };`",
                    ));
                }
            };
            match pattern {
                TokenTree::Ident(name) => Ok(Statement::Bind(name.clone(), parse_rows(rows)?)),
                TokenTree::Group(names) if names.delimiter() == Delimiter::Bracket => {
                    let names = parse_names(names)?;
                    let Rows::List(literals) = parse_rows(rows)? else {
                        return Err(syn::Error::new(
                            names_span(rows),
                            "destructure a list of literals, such as `let [owner, member] = [Role { .. }, Role { .. }];`",
                        ));
                    };
                    if names.len() != literals.len() {
                        return Err(syn::Error::new(
                            names_span(rows),
                            format!("the list has {} literals for {} names", literals.len(), names.len()),
                        ));
                    }
                    Ok(Statement::Destructure(names, literals))
                }
                other => Err(syn::Error::new(
                    other.span(),
                    "expected a name or a list of names, such as `[owner, member]`",
                )),
            }
        }
        [TokenTree::Ident(keyword), rest @ ..] if keyword == "insert" => match parse_rows(rest)? {
            Rows::Repeat(literal, count) => Ok(Statement::Insert(literal, count)),
            _ => Err(syn::Error::new(
                keyword.span(),
                "`insert` takes a repeat, such as `insert [Comment { .. }; 10_000];`",
            )),
        },
        tokens => Ok(Statement::Create(parse_rows(tokens)?)),
    }
}

fn names_span(tokens: &[TokenTree]) -> Span {
    tokens.first().map_or_else(Span::call_site, TokenTree::span)
}

fn parse_names(group: &Group) -> syn::Result<Vec<Ident>> {
    let tokens: Vec<TokenTree> = group.stream().into_iter().collect();
    split(&tokens, ',')
        .into_iter()
        .map(|name| match name.as_slice() {
            [TokenTree::Ident(name)] => Ok(name.clone()),
            _ => Err(syn::Error::new(
                group.span(),
                "expected a list of names, such as `[owner, member]`",
            )),
        })
        .collect()
}

fn parse_rows(tokens: &[TokenTree]) -> syn::Result<Rows> {
    if let [TokenTree::Group(group)] = tokens
        && group.delimiter() == Delimiter::Bracket
    {
        let inner: Vec<TokenTree> = group.stream().into_iter().collect();
        if let Some((literal, count)) = repeat(&inner) {
            return Ok(Rows::Repeat(
                expect_literal(literal, group.span())?,
                parse_count(count, group.span())?,
            ));
        }
        let literals = split(&inner, ',')
            .iter()
            .map(|item| expect_literal(item, group.span()))
            .collect::<syn::Result<Vec<_>>>()?;
        if literals.is_empty() {
            return Err(syn::Error::new(
                group.span(),
                "list at least one literal, such as `[Role { name: \"owner\" }]`",
            ));
        }
        return Ok(Rows::List(literals));
    }

    Ok(Rows::One(expect_literal(tokens, names_span(tokens))?))
}

fn parse_count(tokens: &[TokenTree], span: Span) -> syn::Result<Count> {
    if tokens.is_empty() {
        return Err(syn::Error::new(
            span,
            "expected a count after `;`, such as `[User { .. }; 10]` or `[Comment { .. }; 0..=4]`",
        ));
    }
    let range = tokens.windows(2).any(|pair| {
        matches!(pair, [TokenTree::Punct(first), TokenTree::Punct(second)] if first.as_char() == '.' && second.as_char() == '.')
    });

    Ok(Count {
        tokens: tokens.iter().cloned().collect(),
        range,
    })
}

fn expect_literal(tokens: &[TokenTree], span: Span) -> syn::Result<Literal> {
    parse_literal(tokens)?.ok_or_else(|| {
        syn::Error::new(
            names_span(tokens).join(span).unwrap_or(span),
            "expected a model and its fields, such as `User { name: \"Taylor\" }` or `User { .. }`, or a factory \
             and its fields, such as `User::factory().unverified() { .. }`",
        )
    })
}

/// Parses `Model { .. }` or `Model::factory().state() { .. }`, or returns `None` for any other
/// tokens.
fn parse_literal(tokens: &[TokenTree]) -> syn::Result<Option<Literal>> {
    let Some((TokenTree::Group(body), target)) = tokens.split_last() else {
        return Ok(None);
    };
    if body.delimiter() != Delimiter::Brace || target.is_empty() {
        return Ok(None);
    }
    let target: TokenStream = target.iter().cloned().collect();
    let (factory, model) = if let Ok(model) = syn::parse2::<Path>(target.clone()) {
        (quote_spanned!(model_span(&model)=> #model::factory()), model)
    } else if let Ok(expr) = syn::parse2::<Expr>(target.clone())
        && let Some(model) = factory_model(expr)
    {
        (target, model)
    } else {
        return Ok(None);
    };

    Ok(Some(Literal {
        factory,
        model,
        fields: parse_fields(body)?,
    }))
}

fn model_span(model: &Path) -> Span {
    model
        .segments
        .last()
        .map_or_else(Span::call_site, |segment| segment.ident.span())
}

/// The model of a factory expression, such as `User` in `User::factory().unverified()`.
fn factory_model(expr: Expr) -> Option<Path> {
    match expr {
        Expr::MethodCall(call) => factory_model(*call.receiver),
        Expr::Call(call) if call.args.is_empty() => match *call.func {
            Expr::Path(path) if path.qself.is_none() && path.path.segments.len() > 1 => {
                let mut model = path.path;
                let function = model.segments.pop()?.into_value();
                (function.ident == "factory" && function.arguments.is_none()).then(|| {
                    let last = model
                        .segments
                        .pop()
                        .expect("the path has a segment before `factory`")
                        .into_value();
                    model.segments.push(last);
                    model
                })
            }
            _ => None,
        },
        _ => None,
    }
}

fn parse_fields(body: &Group) -> syn::Result<Vec<Field>> {
    let tokens: Vec<TokenTree> = body.stream().into_iter().collect();
    let items = split(&tokens, ',');
    let mut fields: Vec<Field> = Vec::new();
    for (position, item) in items.iter().enumerate() {
        let field = match item.as_slice() {
            [TokenTree::Punct(first), TokenTree::Punct(second)]
                if first.as_char() == '.' && second.as_char() == '.' =>
            {
                if position + 1 != items.len() {
                    return Err(syn::Error::new(first.span(), "`..` comes after the other fields"));
                }
                continue;
            }
            [TokenTree::Ident(ident)] => Field {
                ident: ident.clone(),
                value: Value::Shorthand,
            },
            [TokenTree::Ident(ident), TokenTree::Punct(colon), value @ ..]
                if colon.as_char() == ':' && !value.is_empty() =>
            {
                Field {
                    ident: ident.clone(),
                    value: parse_value(value)?,
                }
            }
            [first, ..] => {
                return Err(syn::Error::new(
                    first.span(),
                    "expected a field, such as `title: \"Hello\"`",
                ));
            }
            [] => return Err(syn::Error::new(body.span(), "expected a field after `,`")),
        };
        if fields.iter().any(|earlier| earlier.ident == field.ident) {
            return Err(syn::Error::new(
                field.ident.span(),
                format!("`{}` is given twice", field.ident),
            ));
        }
        fields.push(field);
    }

    Ok(fields)
}

fn parse_value(tokens: &[TokenTree]) -> syn::Result<Value> {
    if let [TokenTree::Group(group)] = tokens
        && group.delimiter() == Delimiter::Bracket
    {
        let inner: Vec<TokenTree> = group.stream().into_iter().collect();
        if let Some((literal, count)) = repeat(&inner) {
            return Ok(Value::Repeat(
                expect_literal(literal, group.span())?,
                parse_count(count, group.span())?,
            ));
        }
        let related = split(&inner, ',')
            .into_iter()
            .map(|item| Ok(parse_literal(&item)?.map_or(Related::Attach(item), Related::Create)))
            .collect::<syn::Result<Vec<_>>>()?;
        if related.is_empty() {
            return Err(syn::Error::new(
                group.span(),
                "list at least one related row, such as `[Tag { .. }]`",
            ));
        }
        return Ok(Value::Related(related));
    }

    Ok(parse_literal(tokens)?.map_or_else(|| Value::Expr(tokens.to_vec()), Value::Parent))
}

/// The rows of a top-level statement, created and awaited.
fn create_rows(rows: &Rows, bound: &[Ident]) -> TokenStream {
    match rows {
        Rows::One(literal) => create_one(literal, bound),
        Rows::Repeat(literal, count) => {
            let many = many(literal, count, bound, true);
            quote!(#many.create().await?)
        }
        Rows::List(literals) => {
            let rows = literals.iter().map(|literal| create_one(literal, bound));
            quote!(::std::vec![#(#rows),*])
        }
    }
}

fn create_one(literal: &Literal, bound: &[Ident]) -> TokenStream {
    let factory = one(literal, bound);
    let recycle = recycle(bound);
    quote!(#factory #recycle.create().await?)
}

/// The `recycle` calls that give a statement's factories the models of the earlier statements.
fn recycle(bound: &[Ident]) -> TokenStream {
    quote!(#(.recycle(::core::clone::Clone::clone(&#bound)))*)
}

/// The factory of one row of `literal`, with its fields set in a state.
fn one(literal: &Literal, bound: &[Ident]) -> TokenStream {
    let factory = &literal.factory;
    if literal.fields.is_empty() {
        return quote!(#factory);
    }
    let fields = fields(literal, bound, false);
    quote!(#factory.state(#fields))
}

/// `count` rows of `literal`, with their fields set in a sequence. At the top level, the
/// statement recycles the earlier statements' models.
fn many(literal: &Literal, count: &Count, bound: &[Ident], top: bool) -> TokenStream {
    let factory = &literal.factory;
    let count = match count {
        Count { tokens, range: true } => quote!(::laravel::model::__world_count(#tokens)),
        Count { tokens, range: false } => quote!(#tokens),
    };
    let recycle = top.then(|| recycle(bound));
    let sequence = (!literal.fields.is_empty()).then(|| {
        let fields = fields(literal, bound, true);
        quote!(.sequence(#fields))
    });

    // The model's span puts a child of the wrong model's error on the model, not on the block.
    quote_spanned!(model_span(&literal.model)=> #factory #recycle.count(#count) #sequence)
}

/// The closure that sets `literal`'s fields on each row. A factory's closures are `'static`, so
/// it moves in clones of the bindings that its fields name.
fn fields(literal: &Literal, bound: &[Ident], indexed: bool) -> TokenStream {
    let captured: Vec<&Ident> = bound.iter().filter(|name| literal_names(literal, name)).collect();
    let model = &literal.model;
    let setters = literal.fields.iter().map(|Field { ident, value }| match value {
        Value::Expr(value) => {
            let value = column_value(value, bound);
            quote_spanned!(ident.span()=> let __row = __row.#ident(#value);)
        }
        Value::Shorthand => {
            let value = column_value(&[TokenTree::Ident(ident.clone())], bound);
            quote_spanned!(ident.span()=> let __row = __row.#ident(#value);)
        }
        Value::Parent(parent) => {
            // A create, not a factory, so recycling doesn't replace the parent the field asks for.
            let parent = one(parent, bound);
            quote_spanned!(ident.span()=> let __row = __row.#ident(#parent.create());)
        }
        Value::Repeat(child, count) => {
            let children = many(child, count, bound, false);
            quote_spanned!(ident.span()=> let __row = __row.has(#model::#ident, #children);)
        }
        Value::Related(related) => {
            let calls = related.iter().map(|related| {
                let children = match related {
                    Related::Create(child) => one(child, bound),
                    Related::Attach(value) => by_reference(value, bound),
                };
                quote_spanned!(ident.span()=> let __row = __row.has(#model::#ident, #children);)
            });
            quote!(#(#calls)*)
        }
    });
    let (params, index) = if indexed {
        (quote!(__row, fake: &mut ::laravel::model::Faker, index: usize), None)
    } else {
        (
            quote!(__row, fake: &mut ::laravel::model::Faker),
            Some(quote!(let index: usize = 0;)),
        )
    };

    quote!({
        #(let #captured = ::core::clone::Clone::clone(&#captured);)*
        move |#params| {
            #index
            let _ = (&fake, index);
            #(#setters)*
            __row
        }
    })
}

/// A field's value. A literal `None` is typed by the column it clears, as in `create!`.
fn column_value(tokens: &[TokenTree], bound: &[Ident]) -> TokenStream {
    match tokens {
        [TokenTree::Ident(none)] if none == "None" => {
            quote_spanned!(none.span()=> ::laravel::model::Null(::core::marker::PhantomData))
        }
        tokens => by_reference(tokens, bound),
    }
}

/// `tokens`, with a binding such as `taylor`, alone or in a tuple, passed by reference, since the
/// closure runs once for each row.
fn by_reference(tokens: &[TokenTree], bound: &[Ident]) -> TokenStream {
    match tokens {
        [TokenTree::Ident(name)] if bound.contains(name) => quote_spanned!(name.span()=> &#name),
        [TokenTree::Group(group)] if group.delimiter() == Delimiter::Parenthesis => {
            let inner: Vec<TokenTree> = group.stream().into_iter().collect();
            let items = split(&inner, ',').into_iter().map(|item| by_reference(&item, bound));
            let mut tuple = Group::new(Delimiter::Parenthesis, quote!(#(#items,)*));
            tuple.set_span(group.span());
            quote!(#tuple)
        }
        tokens => tokens.iter().cloned().collect(),
    }
}

/// Whether `literal` names the binding `name` anywhere, including in nested literals.
fn literal_names(literal: &Literal, name: &Ident) -> bool {
    let factory: Vec<TokenTree> = literal.factory.clone().into_iter().collect();
    names(&factory, name)
        || literal.fields.iter().any(|field| match &field.value {
            Value::Expr(value) => names(value, name),
            Value::Shorthand => field.ident == *name,
            Value::Parent(parent) => literal_names(parent, name),
            Value::Repeat(child, count) => {
                literal_names(child, name) || names(&count.tokens.clone().into_iter().collect::<Vec<_>>(), name)
            }
            Value::Related(related) => related.iter().any(|related| match related {
                Related::Create(child) => literal_names(child, name),
                Related::Attach(value) => names(value, name),
            }),
        })
}

fn names(tokens: &[TokenTree], name: &Ident) -> bool {
    tokens.iter().any(|token| match token {
        TokenTree::Ident(ident) => ident == name,
        TokenTree::Group(group) => names(&group.stream().into_iter().collect::<Vec<_>>(), name),
        _ => false,
    })
}

/// The literal and count of a repeat's tokens, `Task { .. }; 5..=12`, split at the `;`.
fn repeat(tokens: &[TokenTree]) -> Option<(&[TokenTree], &[TokenTree])> {
    let semicolon = tokens
        .iter()
        .position(|token| matches!(token, TokenTree::Punct(punct) if punct.as_char() == ';'))?;

    Some((&tokens[..semicolon], &tokens[semicolon + 1..]))
}

/// Splits `tokens` on a punctuation character outside groups, dropping one trailing separator.
fn split(tokens: &[TokenTree], separator: char) -> Vec<Vec<TokenTree>> {
    let mut parts = vec![Vec::new()];
    for token in tokens {
        match token {
            TokenTree::Punct(punct) if punct.as_char() == separator => parts.push(Vec::new()),
            token => parts.last_mut().expect("starts with one part").push(token.clone()),
        }
    }
    if parts.last().is_some_and(Vec::is_empty) {
        parts.pop();
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_worlds_have_actionable_errors() {
        for (input, message) in [
            (quote!(let = User { .. };), "expected a binding"),
            (quote!(let taylor = User;), "expected a model and its fields"),
            (
                quote!(let [a, b] = [Role { .. }];),
                "the list has 1 literals for 2 names",
            ),
            (quote!(let [a, b] = Role { .. };), "destructure a list of literals"),
            (quote!(insert User { .. };), "`insert` takes a repeat"),
            (quote!([User { .. };];), "expected a count after `;`"),
            (quote!(User { name, name };), "`name` is given twice"),
            (quote!(User { .., name };), "`..` comes after the other fields"),
            (quote!(let a = User { .. }; let a = User { .. };), "`a` is bound twice"),
            (quote!(Post { tags: [] };), "list at least one related row"),
        ] {
            let error = expand(input.clone())
                .err()
                .unwrap_or_else(|| panic!("`{input}` should fail"));
            assert!(error.to_string().contains(message), "`{input}` failed with `{error}`");
        }
    }

    #[test]
    fn a_factory_expression_names_its_model() {
        let model =
            |tokens: TokenStream| factory_model(syn::parse2(tokens).unwrap()).map(|path| quote!(#path).to_string());

        assert_eq!(model(quote!(User::factory().unverified())), Some("User".into()));
        assert_eq!(
            model(quote!(crate::models::User::factory())),
            Some("crate :: models :: User".into())
        );
        assert_eq!(model(quote!(User::create())), None);
        assert_eq!(model(quote!(factory())), None);
    }
}
