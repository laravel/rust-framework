use super::super::expr::Operand as _;
use super::super::{Builder, Rows, col, exists, table};
use super::{Aggregate, Compiler, Insert};
use crate::Result;
use crate::db::{self, Driver, Value};

use Driver::{MySql, Postgres, Sqlite};

fn compile(
    driver: Driver,
    statement: impl FnOnce(&mut Compiler) -> Result<()>,
) -> Result<(String, Vec<Value<'static>>)> {
    let mut compiler = Compiler::new(driver);
    statement(&mut compiler)?;
    Ok(compiler.finish())
}

fn select(driver: Driver, query: &Builder<'_>) -> String {
    compile(driver, |compiler| compiler.select(&query.select)).unwrap().0
}

fn value<'a>(value: impl Into<Value<'a>>) -> Value<'a> {
    value.into()
}

fn texts(bindings: &[Value<'_>]) -> Vec<String> {
    bindings
        .iter()
        .map(|value| match value {
            Value::Text(Some(text)) => text.to_string(),
            Value::Integer(Some(number)) => number.to_string(),
            Value::BigInteger(Some(number)) => number.to_string(),
            other => format!("{other:?}"),
        })
        .collect()
}

#[test]
fn filters_combine_with_and_and_group_or_by_construction() {
    let query = table("users")
        .filter(col("votes").gt(100))
        .filter(col("status").eq("active").or(col("name").eq("John")))
        .filter(!col("banned").eq(true).and(col("role").ne("admin")))
        .order_by(col("name").desc())
        .order_by("id")
        .limit(10)
        .offset(5);

    assert_eq!(
        select(Postgres, &query),
        r#"select * from "users" where "votes" > $1 and ("status" = $2 or "name" = $3) and not ("banned" = $4 and "role" != $5) order by "name" desc, "id" asc limit 10 offset 5"#
    );
    assert_eq!(
        select(MySql, &query),
        "select * from `users` where `votes` > ? and (`status` = ? or `name` = ?) and not (`banned` = ? and `role` != ?) order by `name` desc, `id` asc limit 10 offset 5"
    );
}

#[test]
fn identifiers_split_on_dots_alias_and_escape_their_quotes() {
    let query = table("app.users as u").select(["u.name as author", "u.*", "we\"ird", "back`tick"]);

    assert_eq!(
        select(Sqlite, &query),
        r#"select "u"."name" as "author", "u".*, "we""ird", "back`tick" from "app"."users" as "u""#
    );
    assert_eq!(
        select(MySql, &query),
        "select `u`.`name` as `author`, `u`.*, `we\"ird`, `back``tick` from `app`.`users` as `u`"
    );
}

#[test]
fn empty_lists_match_nothing_or_everything_instead_of_failing() {
    let none: Vec<i64> = Vec::new();
    let query = table("users")
        .filter(col("id").is_in(none.clone()))
        .filter(col("id").not_in(none))
        .filter(!col("id").is_in([1, 2]));

    assert_eq!(
        select(Postgres, &query),
        r#"select * from "users" where 0 = 1 and 1 = 1 and "id" not in ($1, $2)"#
    );
}

#[test]
fn postgres_numbers_placeholders_across_raw_fragments_and_subqueries() {
    let minimum = 5;
    let ids = [7_i64, 8];
    let authors = table("posts").select(["user_id"]).filter(col("votes").gt(2));
    let query = table("users")
        .filter(col("a").eq(1))
        .filter(db::raw!("votes > {minimum} or id in ({...ids})"))
        .filter(col("id").is_in(authors))
        .filter(col("b").eq("x"));

    let (sql, bindings) = compile(Postgres, |compiler| compiler.select(&query.select)).unwrap();
    assert_eq!(
        sql,
        r#"select * from "users" where "a" = $1 and (votes > $2 or id in ($3, $4)) and "id" in (select "user_id" from "posts" where "votes" > $5) and "b" = $6"#
    );
    assert_eq!(texts(&bindings), ["1", "5", "7", "8", "2", "x"]);
    // PostgreSQL caches parameter types by statement text, so `eq(1)` must bind like `eq(1_i64)`...
    assert!(matches!(bindings[0], Value::BigInteger(Some(1))));
    assert_eq!(
        select(Sqlite, &query),
        r#"select * from "users" where "a" = ? and (votes > ? or id in (?, ?)) and "id" in (select "user_id" from "posts" where "votes" > ?) and "b" = ?"#
    );

    let empty: Vec<i64> = Vec::new();
    let raw = table("users").filter(db::raw!("id in ({...empty})"));
    assert!(compile(Sqlite, |compiler| compiler.select(&raw.select)).is_err());
}

#[test]
fn comparisons_with_null_compile_to_null_checks() {
    let query = table("users")
        .filter(col("deleted_at").eq(None::<i64>))
        .filter(col("verified_at").ne(None::<i64>))
        .filter(col("nickname").is_null())
        .filter(col("updated_at").gt(col("created_at")))
        .filter(col("votes").between(1, 10));

    assert_eq!(
        select(Postgres, &query),
        r#"select * from "users" where "deleted_at" is null and "verified_at" is not null and "nickname" is null and "updated_at" > "created_at" and "votes" between $1 and $2"#
    );
}

#[test]
fn exists_compiles_correlated_subqueries_and_their_negation() {
    let orders = || table("orders").filter(col("orders.user_id").eq(col("users.id")));
    let query = table("users").filter(exists(orders())).filter(!exists(orders()));

    assert_eq!(
        select(Postgres, &query),
        r#"select * from "users" where exists (select * from "orders" where "orders"."user_id" = "users"."id") and not exists (select * from "orders" where "orders"."user_id" = "users"."id")"#
    );
}

#[test]
fn like_ignores_case_everywhere_and_escapes_literal_text() {
    let query = table("users")
        .filter(col("name").like("Tay%"))
        .filter(col("name").like_case_sensitive("T*a?y_l%"))
        .filter(col("email").starts_with("50%_off\\"));

    let (sql, bindings) = compile(Postgres, |compiler| compiler.select(&query.select)).unwrap();
    assert_eq!(
        sql,
        r#"select * from "users" where "name"::text ilike $1 and "name"::text like $2 and "email"::text ilike $3"#
    );
    assert_eq!(texts(&bindings), ["Tay%", "T*a?y_l%", "50\\%\\_off\\\\%"]);

    assert_eq!(
        select(MySql, &query),
        "select * from `users` where `name` like ? and `name` like binary ? and `email` like ?"
    );

    let (sql, bindings) = compile(Sqlite, |compiler| compiler.select(&query.select)).unwrap();
    assert_eq!(
        sql,
        r#"select * from "users" where "name" like ? and "name" glob ? and "email" like ? escape '\'"#
    );
    assert_eq!(texts(&bindings)[1], "T[*]a[?]y?l*");
}

#[test]
fn date_parts_use_each_dialects_functions() {
    let query = table("users")
        .filter(col("created_at").date().eq("2026-10-20"))
        .filter(col("created_at").year().eq(2026));

    assert_eq!(
        select(Postgres, &query),
        r#"select * from "users" where "created_at"::date = $1 and extract(year from "created_at") = $2"#
    );
    assert_eq!(
        select(MySql, &query),
        "select * from `users` where date(`created_at`) = ? and year(`created_at`) = ?"
    );
    assert_eq!(
        select(Sqlite, &query),
        r#"select * from "users" where date("created_at") = ? and cast(strftime('%Y', "created_at") as integer) = ?"#
    );
}

#[test]
fn json_paths_and_containment_follow_each_dialect() {
    let query = table("users")
        .filter(col("options").json("address->city").eq("Oslo"))
        .filter(col("options").json("tags").json("0").eq("a"))
        .filter(col("options").json("languages").json_contains("en"));

    let (sql, bindings) = compile(Postgres, |compiler| compiler.select(&query.select)).unwrap();
    assert_eq!(
        sql,
        r#"select * from "users" where "options"->'address'->>'city' = $1 and "options"->'tags'->>0 = $2 and ("options"->'languages')::jsonb @> cast($3 as jsonb)"#
    );
    assert_eq!(texts(&bindings)[2], "\"en\"");
    assert_eq!(
        select(MySql, &query),
        r#"select * from `users` where json_unquote(json_extract(`options`, '$."address"."city"')) = ? and json_unquote(json_extract(`options`, '$."tags"[0]')) = ? and json_contains(`options`, ?, '$."languages"')"#
    );
    let (sql, bindings) = compile(Sqlite, |compiler| compiler.select(&query.select)).unwrap();
    assert_eq!(
        sql,
        r#"select * from "users" where json_extract("options", '$."address"."city"') = ? and json_extract("options", '$."tags"[0]') = ? and exists (select 1 from json_each("options", '$."languages"') where "json_each"."value" is ?)"#
    );
    assert_eq!(texts(&bindings)[2], "en");

    let quoted = table("users").filter(col("options").json("it's").eq(1));
    assert!(compile(Postgres, |compiler| compiler.select(&quoted.select)).is_err());
    let object = table("users").filter(col("options").json_contains(serde_json::json!({"a": 1})));
    assert!(compile(Sqlite, |compiler| compiler.select(&object.select)).is_err());
}

#[test]
fn unsupported_dialect_features_return_errors() {
    let query = table("posts").filter(col("body").matches_full_text("rust"));

    assert_eq!(
        select(Postgres, &query),
        r#"select * from "posts" where (to_tsvector('english', "body")) @@ plainto_tsquery('english', $1)"#
    );
    assert_eq!(
        select(MySql, &query),
        "select * from `posts` where match (`body`) against (? in natural language mode)"
    );
    let error = compile(Sqlite, |compiler| compiler.select(&query.select)).unwrap_err();
    assert!(error.to_string().contains("full-text search on SQLite"), "{error}");
}

#[test]
fn unions_apply_the_base_querys_sorts_and_limit_to_the_combined_result() {
    let query = table("a")
        .select(["id"])
        .union(table("b").select(["id"]).limit(1))
        .union_all(table("c").select(["id"]))
        .order_by("id")
        .limit(5);

    assert_eq!(
        select(Postgres, &query),
        r#"(select "id" from "a") union (select "id" from "b" limit 1) union all (select "id" from "c") order by "id" asc limit 5"#
    );
    assert_eq!(
        select(Sqlite, &query),
        r#"select * from (select "id" from "a") union select * from (select "id" from "b" limit 1) union all select * from (select "id" from "c") order by "id" asc limit 5"#
    );
}

#[test]
fn locks_offsets_and_random_order_follow_each_dialect() {
    let shared = table("users").shared_lock();
    let update = table("users").lock_for_update();
    assert_eq!(select(Postgres, &shared), r#"select * from "users" for share"#);
    assert_eq!(select(MySql, &shared), "select * from `users` lock in share mode");
    assert_eq!(select(MySql, &update), "select * from `users` for update");
    assert_eq!(select(Sqlite, &update), r#"select * from "users""#);

    let skipped = table("users").offset(10).in_random_order();
    assert_eq!(
        select(Postgres, &skipped),
        r#"select * from "users" order by RANDOM() offset 10"#
    );
    assert_eq!(
        select(MySql, &skipped),
        "select * from `users` order by RAND() limit 18446744073709551615 offset 10"
    );
    assert_eq!(
        select(Sqlite, &skipped),
        r#"select * from "users" order by RANDOM() limit -1 offset 10"#
    );
}

#[test]
fn aggregates_drop_sorts_and_wrap_grouped_or_limited_queries() {
    let query = table("users").filter(col("votes").gt(1)).order_by("name");
    let (sql, _) = compile(Postgres, |compiler| {
        compiler.aggregate(&query.select, Aggregate::Count, None)
    })
    .unwrap();
    assert_eq!(sql, r#"select count(*) as "aggregate" from "users" where "votes" > $1"#);

    let grouped = table("users").select(["role"]).group_by(["role"]);
    let (sql, _) = compile(Postgres, |compiler| {
        compiler.aggregate(&grouped.select, Aggregate::Count, None)
    })
    .unwrap();
    assert_eq!(
        sql,
        r#"select count(*) as "aggregate" from (select "role" from "users" group by "role") as "temp_table""#
    );

    let limited = table("users").order_by("votes").limit(3);
    let votes = col("users.votes");
    let (sql, _) = compile(Sqlite, |compiler| {
        compiler.aggregate(&limited.select, Aggregate::Max, Some(&votes))
    })
    .unwrap();
    assert_eq!(
        sql,
        r#"select max("votes") as "aggregate" from (select * from "users" order by "votes" asc limit 3) as "temp_table""#
    );

    let (sql, _) = compile(Postgres, |compiler| compiler.exists(&query.select)).unwrap();
    assert_eq!(
        sql,
        r#"select exists(select * from "users" where "votes" > $1 order by "name" asc) as "exists""#
    );
}

#[test]
fn joins_compile_every_kind_and_subqueries() {
    let latest = table("posts").select(["user_id"]).filter(col("published").eq(true));
    let query = table("users")
        .join("contacts", col("users.id").eq(col("contacts.user_id")))
        .left_join(
            "orders as o",
            col("o.user_id").eq(col("users.id")).or(col("o.guest").eq(true)),
        )
        .right_join("teams", col("teams.id").eq(col("users.team_id")))
        .cross_join("colors")
        .join_sub(latest, "latest", col("latest.user_id").eq(col("users.id")))
        .filter(col("users.active").eq(true));

    assert_eq!(
        select(Postgres, &query),
        r#"select * from "users" inner join "contacts" on "users"."id" = "contacts"."user_id" left join "orders" as "o" on "o"."user_id" = "users"."id" or "o"."guest" = $1 right join "teams" on "teams"."id" = "users"."team_id" cross join "colors" inner join (select "user_id" from "posts" where "published" = $2) as "latest" on "latest"."user_id" = "users"."id" where "users"."active" = $3"#
    );
}

#[test]
fn inserts_align_columns_and_handle_conflicts_per_dialect() {
    let users = table("users");
    let rows = Rows::new([
        vec![("email", value("a@example.com")), ("votes", value(1_i64))],
        vec![("votes", value(2_i64)), ("email", value("b@example.com"))],
    ])
    .unwrap();

    let (sql, bindings) = compile(Postgres, |compiler| {
        compiler.insert(&users.select, &rows, &Insert::Plain)
    })
    .unwrap();
    assert_eq!(
        sql,
        r#"insert into "users" ("email", "votes") values ($1, $2), ($3, $4)"#
    );
    assert_eq!(texts(&bindings), ["a@example.com", "1", "b@example.com", "2"]);

    let ignore = |driver| {
        compile(driver, |compiler| {
            compiler.insert(&users.select, &rows, &Insert::Ignore)
        })
        .unwrap()
        .0
    };
    assert!(ignore(Postgres).ends_with("($3, $4) on conflict do nothing"));
    assert!(ignore(MySql).starts_with("insert ignore into `users`"));
    assert!(ignore(Sqlite).starts_with(r#"insert or ignore into "users""#));

    let upsert = Insert::Upsert {
        unique_by: vec!["email".into()],
        update: vec!["votes".into()],
    };
    let upsert = |driver| {
        compile(driver, |compiler| compiler.insert(&users.select, &rows, &upsert))
            .unwrap()
            .0
    };
    assert_eq!(
        upsert(Sqlite),
        r#"insert into "users" ("email", "votes") values (?, ?), (?, ?) on conflict ("email") do update set "votes" = "excluded"."votes""#
    );
    assert_eq!(
        upsert(MySql),
        "insert into `users` (`email`, `votes`) values (?, ?), (?, ?) on duplicate key update `votes` = values(`votes`)"
    );

    let one = Rows::new([[("email", value("c@example.com"))]]).unwrap();
    let returning = |driver| {
        compile(driver, |compiler| {
            compiler.insert(&users.select, &one, &Insert::ReturningId("id"))
        })
        .unwrap()
        .0
    };
    assert_eq!(
        returning(Postgres),
        r#"insert into "users" ("email") values ($1) returning "id""#
    );
    assert_eq!(returning(MySql), "insert into `users` (`email`) values (?)");

    let empty = Rows::new([Vec::<(&str, Value<'_>)>::new()]).unwrap();
    let defaults = |driver| {
        compile(driver, |compiler| {
            compiler.insert(&users.select, &empty, &Insert::Plain)
        })
        .unwrap()
        .0
    };
    assert_eq!(defaults(Sqlite), r#"insert into "users" default values"#);
    assert_eq!(defaults(MySql), "insert into `users` () values ()");

    assert!(
        Rows::new([
            vec![("a", value(1_i64)), ("b", value(2_i64))],
            vec![("a", value(1_i64))]
        ])
        .is_err()
    );
    assert!(Rows::new([vec![("a", value(1_i64)), ("a", value(2_i64))]]).is_err());
}

#[test]
fn updates_and_deletes_bind_assignments_first_and_select_row_ids_for_limits_and_joins() {
    let assignments = vec![("users.votes".to_owned(), col("votes").add(value(1_i64).into_expr()))];
    let limited = table("users").filter(col("id").gt(5)).order_by("id").limit(3);

    let (sql, bindings) = compile(Postgres, |compiler| compiler.update(&limited.select, &assignments)).unwrap();
    assert_eq!(
        sql,
        r#"update "users" set "votes" = "votes" + $1 where "ctid" in (select "users"."ctid" from "users" where "id" > $2 order by "id" asc limit 3)"#
    );
    assert_eq!(texts(&bindings), ["1", "5"]);
    assert_eq!(
        compile(MySql, |compiler| compiler.update(&limited.select, &assignments))
            .unwrap()
            .0,
        "update `users` set `users`.`votes` = `votes` + ? where `id` > ? order by `id` asc limit 3"
    );

    let joined = || {
        table("users")
            .join("contacts", col("contacts.user_id").eq(col("users.id")))
            .filter(col("contacts.spam").eq(true))
    };
    assert_eq!(
        compile(MySql, |compiler| compiler.delete(&joined().select)).unwrap().0,
        "delete `users` from `users` inner join `contacts` on `contacts`.`user_id` = `users`.`id` where `contacts`.`spam` = ?"
    );
    assert_eq!(
        compile(Sqlite, |compiler| compiler.delete(&joined().select)).unwrap().0,
        r#"delete from "users" where "rowid" in (select "users"."rowid" from "users" inner join "contacts" on "contacts"."user_id" = "users"."id" where "contacts"."spam" = ?)"#
    );
    assert_eq!(
        compile(Postgres, |compiler| compiler
            .delete(&table("users").filter(col("votes").lt(10)).select))
        .unwrap()
        .0,
        r#"delete from "users" where "votes" < $1"#
    );
    assert!(compile(MySql, |compiler| compiler.delete(&joined().limit(1).select)).is_err());
}
