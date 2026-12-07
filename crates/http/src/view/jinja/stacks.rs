use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use minijinja::value::{Kwargs, Object, Value};
use minijinja::{Error, ErrorKind, State};

/// The markup that a render pushed for its layout, and the markers that `stack(..)` wrote in
/// place of it. A render creates one, fills it while the templates run, and drops it at the end,
/// so markup pushed in one render never reaches another render or another request.
#[derive(Debug, Default)]
pub(super) struct Stacks(Mutex<Collected>);

#[derive(Debug, Default)]
struct Collected {
    /// The markup pushed for each stack, in the order it was pushed there.
    pushed: BTreeMap<String, String>,
    /// The marker written by each `stack(..)` call, and the stack that fills it.
    markers: Vec<(String, String)>,
    /// The one-time blocks that this render has already shown.
    shown: BTreeSet<String>,
}

impl Stacks {
    /// The marker that a `stack(..)` call writes, which [`fill`](Self::fill) replaces once the
    /// templates have run. A layout's stack often comes before the page pushes to it, so the
    /// markup can't be read when the stack is written.
    fn marker(&self, name: &str) -> String {
        let mut collected = self.lock();
        let index = collected.markers.len();
        let marker = format!("\u{0}laravel::stack::{index}\u{0}");
        collected.markers.push((marker.clone(), name.to_owned()));
        marker
    }

    fn push(&self, name: &str, markup: &str) {
        self.lock().pushed.entry(name.to_owned()).or_default().push_str(markup);
    }

    /// Whether this render hasn't shown the one-time block `id` yet, marking it as shown.
    fn first_time(&self, id: &str) -> bool {
        self.lock().shown.insert(id.to_owned())
    }

    /// Replaces the marker of each stack with the markup pushed for it, which is nothing when
    /// nothing was pushed.
    pub(super) fn fill(&self, markup: String) -> String {
        let collected = self.lock();
        collected.markers.iter().fold(markup, |markup, (marker, name)| {
            markup.replace(marker, collected.pushed.get(name).map_or("", String::as_str))
        })
    }

    fn lock(&self) -> MutexGuard<'_, Collected> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The context key of the stacks that a template renders with, which no template variable can
/// hold.
const STACKS: &str = "laravel::stacks";

/// The stacks of one render, as `render` gives them to the template's context.
pub(super) fn context(stacks: &Arc<Stacks>) -> Value {
    Value::from_iter([(STACKS, Value::from_object(TemplateStacks(Arc::clone(stacks))))])
}

#[derive(Debug)]
struct TemplateStacks(Arc<Stacks>);

impl Object for TemplateStacks {}

/// `{{ stack("scripts") }}`: the markup that a page, a component, or an included view pushed for
/// the stack during this render, in the order it was pushed. A stack renders nothing when nothing
/// was pushed for it.
pub(super) fn stack(state: &State<'_, '_>, name: &str) -> Result<Value, Error> {
    Ok(Value::from_safe_string(stacks(state, "stack")?.marker(name)))
}

/// `{% call push("scripts") %}..{% endcall %}`: pushes the block's markup to a stack, for the
/// current layout's `stack(..)` to display, and displays nothing where the block is written.
#[expect(
    clippy::needless_pass_by_value,
    reason = "MiniJinja passes keyword arguments by value"
)]
pub(super) fn push(state: &State<'_, '_>, name: &str, options: Kwargs) -> Result<Value, Error> {
    let block = block(&options, "push")?;
    options.assert_all_used()?;

    let markup = block.call(state, &[])?.to_string();
    stacks(state, "push")?.push(name, &markup);

    Ok(Value::from(""))
}

/// `{% call once("styles") %}..{% endcall %}`: displays the block the first time a render reaches
/// it, and nothing when a component that includes it renders it again.
#[expect(
    clippy::needless_pass_by_value,
    reason = "MiniJinja passes keyword arguments by value"
)]
pub(super) fn once(state: &State<'_, '_>, id: &str, options: Kwargs) -> Result<Value, Error> {
    let block = block(&options, "once")?;
    options.assert_all_used()?;

    if !stacks(state, "once")?.first_time(id) {
        return Ok(Value::from(""));
    }

    block.call(state, &[])
}

/// The block that a helper displays, which MiniJinja gives a `{% call %}` with a `caller`
/// keyword argument.
fn block(options: &Kwargs, helper: &str) -> Result<Value, Error> {
    options.get("caller").map_err(|_| {
        Error::new(
            ErrorKind::InvalidOperation,
            format!("`{helper}()` needs a block: use `{{% call {helper}(\"..\") %}}..{{% endcall %}}`"),
        )
    })
}

fn stacks(state: &State<'_, '_>, helper: &str) -> Result<Arc<Stacks>, Error> {
    state
        .lookup(STACKS)
        .and_then(|stacks| {
            stacks
                .downcast_object_ref::<TemplateStacks>()
                .map(|stacks| Arc::clone(&stacks.0))
        })
        .ok_or_else(|| {
            Error::new(
                ErrorKind::InvalidOperation,
                format!("`{helper}()` works inside a view, while the view renders"),
            )
        })
}
