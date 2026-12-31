//! Keeps the stack frames of futures apart. The compiler makes one function of a future and all that it
//! awaits, whose frame has room for what any of them needs. So the deepest calls of one would come on top
//! of the needs of all others.

use core::pin::Pin;

/// Awaits the future with a stack frame of its own, which is there only while that runs.
pub async fn apart<T>(work: Pin<&mut dyn Future<Output = T>>) -> T {
    work.await
}

/// Makes a value for a `place` that is `None`. The compiler puts large futures together on the stack, and
/// then only this function has room for that.
#[inline(never)]
pub fn put<T>(mut place: Pin<&mut Option<T>>, make: impl FnOnce() -> T) {
    place.set(Some(make()));
}

/// Awaits a future that is [`put`] in a place of its own, [`apart`] from others.
#[macro_export]
macro_rules! apart {
    ($future:expr) => {{
        let mut place = ::core::pin::pin!(None);
        $crate::apart::put(place.as_mut(), || $future);
        match place.as_mut().as_pin_mut() {
            Some(future) => $crate::apart::apart(future).await,
            None => ::core::unreachable!("it was put there"),
        }
    }};
}
