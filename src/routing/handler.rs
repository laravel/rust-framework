//! Handlers as the identity of their routes.

use std::any::{TypeId, type_name};

/// A function that handles routes, such as `users::show`: what identifies
/// them, to link to them with [`url::route`](crate::url::route).
///
/// It's implemented for functions and closures with any arguments. Unlike
/// Axum's `Handler`, it doesn't look at what the function returns, so a
/// handler can link to its own route, such as to its next page.
pub trait RouteHandler<T>: 'static {}

macro_rules! route_handler {
    ($($arg:ident),*) => {
        impl<F, R, $($arg),*> RouteHandler<($($arg,)*)> for F where F: FnOnce($($arg),*) -> R + 'static {}
    };
}

route_handler!();
route_handler!(A1);
route_handler!(A1, A2);
route_handler!(A1, A2, A3);
route_handler!(A1, A2, A3, A4);
route_handler!(A1, A2, A3, A4, A5);
route_handler!(A1, A2, A3, A4, A5, A6);
route_handler!(A1, A2, A3, A4, A5, A6, A7);
route_handler!(A1, A2, A3, A4, A5, A6, A7, A8);
route_handler!(A1, A2, A3, A4, A5, A6, A7, A8, A9);
route_handler!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10);
route_handler!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11);
route_handler!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12);
route_handler!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13);
route_handler!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13, A14);
route_handler!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13, A14, A15);
route_handler!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13, A14, A15, A16);

/// A handler's identity: its type, and its path for messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandlerId {
    pub(crate) type_id: TypeId,
    pub(crate) name: &'static str,
}

impl HandlerId {
    /// The identity of a handler. Only its type matters, so it's dropped.
    pub(crate) fn of<H: RouteHandler<T>, T>(handler: H) -> Self {
        drop(handler);

        Self {
            type_id: TypeId::of::<H>(),
            name: type_name::<H>(),
        }
    }
}
