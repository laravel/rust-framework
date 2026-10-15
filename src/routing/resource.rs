//! Resource routes: the conventional routes for creating, reading, updating and deleting a
//! resource, registered from a module of handlers.

use std::collections::HashMap;
use std::fmt;

use axum::handler::Handler;
use http::Method;

use super::router::{Router, join};
use crate::http::middleware::{IntoMiddleware, MiddlewareGroup};

/// One of a resource's conventional actions.
///
/// | Action | Method | URI | Single URI |
/// | --- | --- | --- | --- |
/// | `Index` | `GET` | `/photos` | |
/// | `Create` | `GET` | `/photos/create` | `/profile/create` |
/// | `Store` | `POST` | `/photos` | `/profile` |
/// | `Show` | `GET` | `/photos/{photo}` | `/profile` |
/// | `Edit` | `GET` | `/photos/{photo}/edit` | `/profile/edit` |
/// | `Update` | `PUT`, `PATCH` | `/photos/{photo}` | `/profile` |
/// | `Destroy` | `DELETE` | `/photos/{photo}` | `/profile` |
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    /// List the resources.
    Index,
    /// Show the form for creating a resource.
    Create,
    /// Store a new resource.
    Store,
    /// Show a resource.
    Show,
    /// Show the form for editing a resource.
    Edit,
    /// Update a resource.
    Update,
    /// Delete a resource.
    Destroy,
}

impl Action {
    fn methods(self) -> &'static [Method] {
        match self {
            Self::Index | Self::Create | Self::Show | Self::Edit => &[Method::GET],
            Self::Store => &[Method::POST],
            Self::Update => &[Method::PUT, Method::PATCH],
            Self::Destroy => &[Method::DELETE],
        }
    }

    /// Whether the action is about one existing resource, so its URI names it.
    const fn is_member(self) -> bool {
        matches!(self, Self::Show | Self::Edit | Self::Update | Self::Destroy)
    }

    const fn suffix(self) -> &'static str {
        match self {
            Self::Create => "/create",
            Self::Edit => "/edit",
            _ => "",
        }
    }
}

/// One action, or several, for [`ResourceRoutes::middleware_for`] and
/// [`ResourceRoutes::without_middleware_for`]: `Action::Show` or `[Action::Show, Action::Update]`.
pub trait Actions {
    /// The actions.
    fn into_actions(self) -> Vec<Action>;
}

impl Actions for Action {
    fn into_actions(self) -> Vec<Action> {
        vec![self]
    }
}

impl<const N: usize> Actions for [Action; N] {
    fn into_actions(self) -> Vec<Action> {
        self.to_vec()
    }
}

impl Actions for &[Action] {
    fn into_actions(self) -> Vec<Action> {
        self.to_vec()
    }
}

type Register = Box<dyn FnOnce(&mut Router, &[Method], &str) -> usize>;

/// A resource's handlers, one for each action it handles. The [`resource!`](crate::routing::resource)
/// macro builds one from a module's handlers named after their actions. Build one yourself for
/// handlers with other names:
///
/// ```
/// # use laravel::routing::{Resource, Router};
/// # async fn list_photos() {}
/// fn routes(route: &mut Router) {
///     route.resource("photos", Resource::new().index(list_photos));
/// }
/// ```
#[derive(Default)]
#[must_use = "a resource does nothing until it's registered with `route.resource(..)`"]
pub struct Resource {
    handlers: Vec<(Action, Register)>,
}

macro_rules! actions {
    ($($name:ident => $action:ident: $description:literal),* $(,)?) => {
        $(
            #[doc = $description]
            pub fn $name<H, T>(self, handler: H) -> Self
            where
                H: Handler<T, ()>,
                T: 'static,
            {
                self.action(Action::$action, handler)
            }
        )*
    };
}

impl Resource {
    /// A resource with no actions yet.
    pub fn new() -> Self {
        Self::default()
    }

    fn action<H, T>(mut self, action: Action, handler: H) -> Self
    where
        H: Handler<T, ()>,
        T: 'static,
    {
        self.handlers.retain(|(existing, _)| *existing != action);
        self.handlers.push((
            action,
            Box::new(move |router: &mut Router, methods: &[Method], uri: &str| router.on_index(methods, uri, handler)),
        ));
        self
    }

    actions! {
        index => Index: "Handle listing the resources: `GET /photos`.",
        create => Create: "Handle showing the form for a new resource: `GET /photos/create`.",
        store => Store: "Handle storing a new resource: `POST /photos`.",
        show => Show: "Handle showing a resource: `GET /photos/{photo}`.",
        edit => Edit: "Handle showing the form for editing a resource: `GET /photos/{photo}/edit`.",
        update => Update: "Handle updating a resource: `PUT` and `PATCH /photos/{photo}`.",
        destroy => Destroy: "Handle deleting a resource: `DELETE /photos/{photo}`.",
    }
}

impl fmt::Debug for Resource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.handlers.iter().map(|(action, _)| action))
            .finish()
    }
}

#[doc(hidden)]
pub struct __Missing;

#[doc(hidden)]
pub struct __Probe<T>(pub T);

#[doc(hidden)]
pub trait __SkipAction {
    fn __action(&self, resource: Resource, action: Action) -> Resource;
}

impl __SkipAction for __Probe<__Missing> {
    fn __action(&self, resource: Resource, _: Action) -> Resource {
        resource
    }
}

#[doc(hidden)]
pub trait __AddAction<T> {
    fn __action(&self, resource: Resource, action: Action) -> Resource;
}

impl<H, T> __AddAction<T> for &__Probe<H>
where
    H: Handler<T, ()>,
    T: 'static,
{
    fn __action(&self, resource: Resource, action: Action) -> Resource {
        resource.action(action, self.0.clone())
    }
}

/// A resource's registered routes, to configure further.
///
/// ```
/// use laravel::http::middleware::PreventRequestForgery;
/// use laravel::routing::{Action, Router, resource};
/// # use laravel::http::{Next, Request, Response, middleware};
/// # #[middleware]
/// # async fn authenticate(request: Request, next: Next) -> Response { next.run(request).await }
/// # mod photos { pub mod comments {
/// #     pub async fn index() {}
/// #     pub async fn store() {}
/// #     pub async fn show() {}
/// #     pub async fn destroy() {}
/// # } }
///
/// fn routes(route: &mut Router) {
///     resource!(photos::comments)
///         .shallow()
///         .middleware_for([Action::Store, Action::Destroy], authenticate)
///         .without_middleware_for::<PreventRequestForgery>(Action::Store);
/// }
/// ```
pub struct ResourceRoutes<'a> {
    router: &'a mut Router,
    name: String,
    prefix: String,
    single: bool,
    shallow: bool,
    parameters: HashMap<String, String>,
    routes: Vec<(Action, usize)>,
}

impl<'a> ResourceRoutes<'a> {
    pub(super) fn register(router: &'a mut Router, name: &str, resource: Resource) -> Self {
        let prefix = router.prefix_of_group().to_owned();
        let mut routes = Self {
            router,
            name: name.trim_matches('/').to_owned(),
            prefix,
            single: false,
            shallow: false,
            parameters: HashMap::new(),
            routes: Vec::new(),
        };

        for (action, register) in resource.handlers {
            let index = register(routes.router, action.methods(), &routes.uri(action));
            routes.routes.push((action, index));
        }
        routes.check();

        routes
    }

    /// Add middleware to every action's route.
    pub fn middleware(&mut self, middleware: impl IntoMiddleware) -> &mut Self {
        let middleware = middleware.into_group();
        for (_, index) in &self.routes {
            self.router.route_at(*index).middleware(middleware.clone());
        }
        self
    }

    /// Add middleware to some actions' routes: `.middleware_for(Action::Show, authenticate)`
    /// or `.middleware_for([Action::Store, Action::Update], authenticate)`.
    pub fn middleware_for(&mut self, actions: impl Actions, middleware: impl IntoMiddleware) -> &mut Self {
        let middleware: MiddlewareGroup = middleware.into_group();
        for index in self.indices(actions) {
            self.router.route_at(index).middleware(middleware.clone());
        }
        self
    }

    /// Opt every action's route out of middleware of the given type, even if it comes from a group.
    pub fn without_middleware<M: 'static>(&mut self) -> &mut Self {
        for (_, index) in &self.routes {
            self.router.route_at(*index).without_middleware::<M>();
        }
        self
    }

    /// Opt some actions' routes out of middleware of the given type, even if it comes from a group:
    /// `.without_middleware_for::<PreventRequestForgery>(Action::Store)`.
    pub fn without_middleware_for<M: 'static>(&mut self, actions: impl Actions) -> &mut Self {
        for index in self.indices(actions) {
            self.router.route_at(index).without_middleware::<M>();
        }
        self
    }

    /// Name the resource, rather than after its module's path: `.name("photos.comments")` for
    /// comments on a photo, with URIs such as `/photos/{photo}/comments`.
    pub fn name(&mut self, name: &str) -> &mut Self {
        self.name = name.trim_matches('/').to_owned();
        self.rebuild();
        self.check();
        self
    }

    /// Leave out some of the module's actions: `.except(Action::Destroy)` or
    /// `.except([Action::Create, Action::Edit])`.
    pub fn except(&mut self, actions: impl Actions) -> &mut Self {
        let actions = actions.into_actions();
        // The resource's routes are the router's last, so removing them moves no other route...
        for position in (0..self.routes.len()).rev() {
            let (action, index) = self.routes[position];
            if actions.contains(&action) {
                self.router.remove_at(index);
                self.routes.remove(position);
                for (_, later) in &mut self.routes[position..] {
                    *later -= 1;
                }
            }
        }
        self
    }

    /// Make this a single resource, such as the user's `profile`, so its URIs don't name one:
    /// `/profile` and `/profile/edit`. A single resource can't have an `index` action.
    ///
    /// ```
    /// use laravel::routing::{Router, resource};
    /// # mod profile {
    /// #     pub async fn show() {}
    /// #     pub async fn edit() {}
    /// #     pub async fn update() {}
    /// # }
    ///
    /// fn routes(route: &mut Router) {
    ///     // GET /profile, GET /profile/edit, and PUT and PATCH /profile...
    ///     resource!(profile).single();
    /// }
    /// ```
    pub fn single(&mut self) -> &mut Self {
        self.single = true;
        self.rebuild();
        self.check();
        self
    }

    /// For a nested resource, such as `photos.comments`, register the actions on one existing
    /// resource without their parent: `/comments/{comment}` rather than
    /// `/photos/{photo}/comments/{comment}`. Listing, creating, and storing keep the parent.
    pub fn shallow(&mut self) -> &mut Self {
        self.shallow = true;
        self.rebuild();
        self
    }

    /// Name the parameters of some of the resource's segments, rather than the singular of
    /// each segment: `.parameters([("users", "admin_user")])` routes `/users/{admin_user}`.
    pub fn parameters<'n>(&mut self, names: impl IntoIterator<Item = (&'n str, &'n str)>) -> &mut Self {
        self.parameters.extend(
            names
                .into_iter()
                .map(|(segment, name)| (segment.to_owned(), name.to_owned())),
        );
        self.rebuild();
        self
    }

    fn indices(&self, actions: impl Actions) -> Vec<usize> {
        let actions = actions.into_actions();
        self.routes
            .iter()
            .filter(|(action, _)| actions.contains(action))
            .map(|(_, index)| *index)
            .collect()
    }

    /// Recompute every route's URI after a change to how they're built.
    fn rebuild(&mut self) {
        for (action, index) in self.routes.clone() {
            let uri = join(&self.prefix, &self.uri(action));
            self.router.route_at(index).uri = uri;
        }
    }

    /// Note definitions that can't work, for the application to report when it starts.
    fn check(&mut self) {
        let invalid_name = self.name.is_empty()
            || self
                .name
                .split('.')
                .any(|segment| segment.is_empty() || segment.contains(['/', '{', '}', '?', '*']));

        for (action, index) in &self.routes {
            let problem = if invalid_name {
                Some(format!(
                    "`{}` isn't a resource name: name it like `photos`, or `photos.comments` for a nested resource",
                    self.name
                ))
            } else if self.single && *action == Action::Index {
                Some(format!(
                    "the single resource `{}` can't have an `index` action, since there's only one: leave it out with `.except(Action::Index)`",
                    self.name
                ))
            } else {
                None
            };

            self.router.route_at(*index).problem = problem;
        }
    }

    /// The action's URI, before the group's prefix.
    fn uri(&self, action: Action) -> String {
        let segments: Vec<&str> = self.name.split('.').collect();
        let Some((last, parents)) = segments.split_last() else {
            return String::new();
        };

        let own = if action.is_member() && !self.single {
            format!("/{last}/{{{}}}", self.parameter(last))
        } else {
            format!("/{last}")
        };
        let shallow = self.shallow && !self.single && action.is_member();
        let mut uri: Vec<String> = Vec::new();
        if !shallow {
            uri.extend(
                parents
                    .iter()
                    .map(|segment| format!("/{segment}/{{{}}}", self.parameter(segment))),
            );
        }

        uri.push(own);
        uri.push(action.suffix().to_owned());

        uri.concat()
    }

    /// The parameter naming one of a segment's resources: one given with `parameters`, or the
    /// segment's singular, with dashes as underscores.
    fn parameter(&self, segment: &str) -> String {
        self.parameters
            .get(segment)
            .cloned()
            .unwrap_or_else(|| singular(segment).replace('-', "_"))
    }
}

impl fmt::Debug for ResourceRoutes<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResourceRoutes")
            .field("name", &self.name)
            .field("single", &self.single)
            .field("shallow", &self.shallow)
            .field(
                "actions",
                &self.routes.iter().map(|(action, _)| action).collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

/// The singular of an English plural, for the parameters of resource names such as `photos`.
fn singular(word: &str) -> String {
    const IRREGULAR: [(&str, &str); 8] = [
        ("people", "person"),
        ("children", "child"),
        ("men", "man"),
        ("women", "woman"),
        ("mice", "mouse"),
        ("geese", "goose"),
        ("teeth", "tooth"),
        ("feet", "foot"),
    ];

    if let Some((plural, singular)) = IRREGULAR.iter().find(|(plural, _)| word.ends_with(plural)) {
        return format!("{}{singular}", &word[..word.len() - plural.len()]);
    }
    if let Some(stem) = word.strip_suffix("ies").filter(|stem| !stem.is_empty()) {
        return format!("{stem}y");
    }
    for suffix in ["sses", "shes", "ches", "xes", "zzes", "uses"] {
        if word.ends_with(suffix) {
            return word[..word.len() - 2].to_owned();
        }
    }
    if word.ends_with("ss") || word.ends_with("us") || word.ends_with("is") {
        return word.to_owned();
    }

    word.strip_suffix('s').unwrap_or(word).to_owned()
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case("photos", "photo")]
    #[case("categories", "category")]
    #[case("addresses", "address")]
    #[case("boxes", "box")]
    #[case("watches", "watch")]
    #[case("statuses", "status")]
    #[case("status", "status")]
    #[case("people", "person")]
    #[case("salespeople", "salesperson")]
    #[case("blog-posts", "blog-post")]
    #[case("sheep", "sheep")]
    fn singulars_follow_english_plurals(#[case] plural: &str, #[case] expected: &str) {
        assert_eq!(singular(plural), expected);
    }
}
