use std::collections::HashSet;

use super::AuthConfig;
use crate::routing::HandlerId;
use crate::routing::table::RouteTable;

/// A page that authentication sends users to, which `#[laravel::auth::page(..)]` marks.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum __PageKind {
    /// Where [`Authenticate`](super::Authenticate) sends guests.
    Login,
    /// Where password reset emails link to, with the token in its path.
    ResetPassword,
    /// Where [`RedirectIfAuthenticated`](super::RedirectIfAuthenticated) sends logged-in users.
    Home,
    /// Where [`EnsureEmailIsVerified`](super::EnsureEmailIsVerified) sends users who haven't verified
    /// their email.
    VerificationNotice,
    /// Where verification emails link to, with the user's ID and a hash of their email in its path.
    VerifyEmail,
}

impl __PageKind {
    const fn attribute(self) -> &'static str {
        match self {
            Self::Login => "#[laravel::auth::page(login)]",
            Self::ResetPassword => "#[laravel::auth::page(reset_password)]",
            Self::Home => "#[laravel::auth::page(home)]",
            Self::VerificationNotice => "#[laravel::auth::page(verification_notice)]",
            Self::VerifyEmail => "#[laravel::auth::page(verify_email)]",
        }
    }

    /// The parameters the page's route needs, for the links that open it, and an example route.
    const fn parameters(self) -> (&'static [&'static str], &'static str) {
        match self {
            Self::ResetPassword => (&["token"], "/reset-password/{token}"),
            Self::VerifyEmail => (&["id", "hash"], "/verify-email/{id}/{hash}"),
            Self::Login | Self::Home | Self::VerificationNotice => (&[], ""),
        }
    }
}

/// A handler that `#[laravel::auth::page(..)]` marked, for discovery.
#[doc(hidden)]
#[derive(Debug)]
pub struct __Page {
    pub crate_name: &'static str,
    pub register: fn(&mut AuthConfig),
}

inventory::collect!(__Page);

/// A marked handler, and where it was marked, for startup errors.
#[derive(Debug, Clone, Copy)]
#[doc(hidden)]
pub struct Page {
    #[doc(hidden)]
    pub handler: HandlerId,
    location: &'static str,
}

/// The marked pages.
#[derive(Debug, Clone, Copy, Default)]
#[doc(hidden)]
pub struct Pages {
    pub(crate) login: Option<Page>,
    #[doc(hidden)]
    pub reset_password: Option<Page>,
    pub(crate) home: Option<Page>,
    pub(crate) verification_notice: Option<Page>,
    #[doc(hidden)]
    pub verify_email: Option<Page>,
}

impl Pages {
    fn slot(&mut self, kind: __PageKind) -> &mut Option<Page> {
        match kind {
            __PageKind::Login => &mut self.login,
            __PageKind::ResetPassword => &mut self.reset_password,
            __PageKind::Home => &mut self.home,
            __PageKind::VerificationNotice => &mut self.verification_notice,
            __PageKind::VerifyEmail => &mut self.verify_email,
        }
    }

    fn marked(&self) -> impl Iterator<Item = (__PageKind, Page)> {
        [
            (__PageKind::Login, self.login),
            (__PageKind::ResetPassword, self.reset_password),
            (__PageKind::Home, self.home),
            (__PageKind::VerificationNotice, self.verification_notice),
            (__PageKind::VerifyEmail, self.verify_email),
        ]
        .into_iter()
        .filter_map(|(kind, page)| Some((kind, page?)))
    }

    /// The problems with the marked pages' routes: a page that no route handles, and a page whose
    /// routes lack a parameter its links fill, such as the password reset page's `{token}`.
    #[doc(hidden)]
    pub fn check_routes(&self, routes: &RouteTable) -> Vec<String> {
        let mut problems = Vec::new();
        for (kind, page) in self.marked() {
            let uris: Vec<&str> = routes.uris_of(page.handler).collect();
            let (parameters, example) = kind.parameters();
            let missing = parameters
                .iter()
                .find(|name| !uris.iter().all(|uri| uri.contains(&format!("{{{name}}}"))));
            if uris.is_empty() {
                problems.push(format!(
                    "`{}` is marked `{}` at {}, but no route uses it",
                    page.handler.name,
                    kind.attribute(),
                    page.location
                ));
            } else if let Some(name) = missing {
                problems.push(format!(
                    "`{}` is marked `{}` at {}, so its route needs the `{{{name}}}` parameter, as in `{example}`",
                    page.handler.name,
                    kind.attribute(),
                    page.location,
                ));
            }
        }

        problems
    }

    /// The problems with the verification pages, given whether the session guard's user type
    /// derives `MustVerifyEmail`: a verification page without the derive, or the derive without a
    /// page for its links to open.
    pub(crate) fn check_verification(&self, verifies_emails: bool) -> Vec<String> {
        if verifies_emails {
            return match self.verify_email {
                Some(_) => Vec::new(),
                None => vec![
                    "the session guard's user type derives `MustVerifyEmail`, so verification links need a page \
                     to open: mark the handler of a route such as `/verify-email/{id}/{hash}` \
                     `#[laravel::auth::page(verify_email)]`"
                        .to_owned(),
                ],
            };
        }

        [
            (__PageKind::VerificationNotice, self.verification_notice),
            (__PageKind::VerifyEmail, self.verify_email),
        ]
        .into_iter()
        .filter_map(|(kind, page)| {
            let page = page?;
            Some(format!(
                "`{}` is marked `{}` at {}, but the session guard's users don't verify their email: derive \
                 `MustVerifyEmail` for the user type",
                page.handler.name,
                kind.attribute(),
                page.location
            ))
        })
        .collect()
    }
}

/// Collects the marked pages, from discovery.
#[derive(Debug, Default)]
pub(crate) struct Marks {
    pub(crate) pages: Pages,
    discovered: HashSet<String>,
    pub(crate) conflicts: Vec<String>,
}

impl Marks {
    pub(crate) fn discover(&mut self, crate_name: &str) -> bool {
        self.discovered.insert(crate_name.to_owned())
    }

    pub(crate) fn mark(&mut self, kind: __PageKind, handler: HandlerId, location: &'static str) {
        match self.pages.slot(kind) {
            Some(page) if page.handler != handler => self.conflicts.push(format!(
                "`{}` at {} and `{}` at {} are both marked `{}`: mark one page of each kind",
                page.handler.name,
                page.location,
                handler.name,
                location,
                kind.attribute()
            )),
            Some(_) => {}
            slot @ None => *slot = Some(Page { handler, location }),
        }
    }
}

/// Run the registrations of the pages marked in `crate_name`.
pub(crate) fn discover(auth: &mut AuthConfig, crate_name: &str) {
    for page in inventory::iter::<__Page>
        .into_iter()
        .filter(|page| page.crate_name == crate_name)
    {
        (page.register)(auth);
    }
}

#[cfg(test)]
mod tests {
    use super::{__Page, __PageKind};
    use crate::foundation::StartupError;
    use crate::routing::Router;

    async fn login() {}
    async fn other_login() {}
    async fn reset() {}

    inventory::submit! {
        __Page { crate_name: "two_logins", register: |auth| auth.__page(__PageKind::Login, login, "src/a.rs:1") }
    }
    inventory::submit! {
        __Page { crate_name: "two_logins", register: |auth| auth.__page(__PageKind::Login, other_login, "src/b.rs:2") }
    }
    inventory::submit! {
        __Page { crate_name: "pages", register: |auth| auth.__page(__PageKind::Login, login, "src/a.rs:1") }
    }
    inventory::submit! {
        __Page { crate_name: "pages", register: |auth| auth.__page(__PageKind::ResetPassword, reset, "src/c.rs:3") }
    }

    fn start(crate_name: &'static str, routes: fn(&mut Router)) -> Result<crate::Application, StartupError> {
        crate::Application::configure()
            .replace_env(crate::config::Env::default())
            .with_auth(move |auth, _| {
                auth.discover(crate_name);
            })
            .with_routing(move |routing, _| {
                routing.web(routes);
            })
            .try_create()
    }

    /// The problems that stop the application from creating or serving, as `StartupError::Auth`.
    fn problems(result: Result<crate::Application, StartupError>) -> Vec<String> {
        match result.and_then(|app| app.check_auth_pages()) {
            Err(StartupError::Auth(problems)) => problems,
            Err(error) => panic!("expected invalid pages, got {error}"),
            Ok(()) => panic!("expected invalid pages, but the application serves"),
        }
    }

    #[test]
    fn two_handlers_cannot_be_the_same_page() {
        let problems = problems(start("two_logins", |route| {
            route.get("/login", login);
            route.get("/other-login", other_login);
        }));

        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("src/a.rs:1"), "{problems:?}");
        assert!(problems[0].contains("src/b.rs:2"), "{problems:?}");
        assert!(
            problems[0].contains("are both marked `#[laravel::auth::page(login)]`"),
            "{problems:?}"
        );
    }

    #[test]
    fn marked_pages_need_routes_and_the_reset_page_needs_a_token() {
        let problems = problems(start("pages", |route| {
            route.get("/reset-password", reset);
        }));

        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems[0].contains("`#[laravel::auth::page(login)]` at src/a.rs:1, but no route uses it"));
        assert!(problems[1].contains("its route needs the `{token}` parameter"));
    }

    #[test]
    fn marked_pages_with_routes_serve() {
        start("pages", |route| {
            route.get("/login", login);
            route.get("/reset-password/{token}", reset);
        })
        .unwrap()
        .check_auth_pages()
        .unwrap();
    }
}
