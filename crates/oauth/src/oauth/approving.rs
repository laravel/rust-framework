//! The function that [`OAuthConfig::approving`](super::OAuthConfig::approving) registers.

use std::sync::Arc;

use axum::extract::{FromRequest, FromRequestParts, Request};
use axum::response::{IntoResponse, Response};
use futures_util::future::BoxFuture;

use super::grant::Grant;
use crate::error::Result;

/// The function with its extracted arguments, which waits for the grant.
pub(super) type Extracted = Box<dyn FnOnce(Grant) -> BoxFuture<'static, Result<()>> + Send>;

pub(super) type Approving =
    Arc<dyn Fn(Request) -> BoxFuture<'static, std::result::Result<Extracted, Response>> + Send + Sync>;

/// An async function that takes the [`Grant`], then any extractors, and returns `laravel::Result<()>`.
///
/// An argument that reads the form, such as `Valid<T>`, must come last.
#[diagnostic::on_unimplemented(
    message = "this function can't run when a user approves an app",
    label = "not an approval function",
    note = "it must be async, take a `Grant` first, and return `laravel::Result<()>`",
    note = "every other argument must be an extractor, such as `Authenticated<T>` or `Inject<T>`, and one that reads the form, such as `Valid<T>`, must be the last"
)]
pub trait ApprovalHandler<T>: Clone + Send + Sync + 'static {
    #[doc(hidden)]
    fn __extract(self, request: Request) -> BoxFuture<'static, std::result::Result<Extracted, Response>>;
}

impl<F, Fut> ApprovalHandler<()> for F
where
    F: FnOnce(Grant) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    fn __extract(self, _: Request) -> BoxFuture<'static, std::result::Result<Extracted, Response>> {
        Box::pin(async move {
            let approving: Extracted = Box::new(move |grant| Box::pin(self(grant)));

            Ok(approving)
        })
    }
}

macro_rules! approval_handler {
    ($($part:ident: $Part:ident),*; $last:ident: $Last:ident) => {
        impl<F, Fut, M, $($Part,)* $Last> ApprovalHandler<(M, $($Part,)* $Last)> for F
        where
            F: FnOnce(Grant, $($Part,)* $Last) -> Fut + Clone + Send + Sync + 'static,
            Fut: Future<Output = Result<()>> + Send + 'static,
            $($Part: FromRequestParts<()> + Send + 'static,)*
            $Last: FromRequest<(), M> + Send + 'static,
            M: 'static,
        {
            #[allow(unused_mut, reason = "a function with one extractor doesn't change the parts")]
            fn __extract(self, request: Request) -> BoxFuture<'static, std::result::Result<Extracted, Response>> {
                Box::pin(async move {
                    let (mut parts, body) = request.into_parts();
                    $(let $part = $Part::from_request_parts(&mut parts, &()).await.map_err(IntoResponse::into_response)?;)*
                    let request = Request::from_parts(parts, body);
                    let $last = $Last::from_request(request, &()).await.map_err(IntoResponse::into_response)?;
                    let approving: Extracted = Box::new(move |grant| Box::pin(self(grant, $($part,)* $last)));

                    Ok(approving)
                })
            }
        }
    };
}

approval_handler!(; a1: A1);
approval_handler!(a1: A1; a2: A2);
approval_handler!(a1: A1, a2: A2; a3: A3);
approval_handler!(a1: A1, a2: A2, a3: A3; a4: A4);
approval_handler!(a1: A1, a2: A2, a3: A3, a4: A4; a5: A5);
approval_handler!(a1: A1, a2: A2, a3: A3, a4: A4, a5: A5; a6: A6);
approval_handler!(a1: A1, a2: A2, a3: A3, a4: A4, a5: A5, a6: A6; a7: A7);
approval_handler!(a1: A1, a2: A2, a3: A3, a4: A4, a5: A5, a6: A6, a7: A7; a8: A8);
