//! Shared ownership of an engine context.

use crate::runtime::raw::Deferred;
use core::mem::ManuallyDrop;
use core::ptr::NonNull;
use opon_vm::host::RealmHandle;
use std::sync::Arc;

/// Keeps a context alive, and through it the runtime.
pub(crate) struct ContextOwner<R> {
    handle: ManuallyDrop<Reference>,
    deferred: Arc<Deferred>,
    rt: R,
}

struct Reference(NonNull<RealmHandle>);
impl Drop for Reference {
    fn drop(&mut self) {
        // SAFETY: owned.
        unsafe { RealmHandle::release(self.0) };
    }
}

impl<R> ContextOwner<R> {
    /// Takes over a reference to the handle.
    pub fn new(handle: NonNull<RealmHandle>, deferred: Arc<Deferred>, rt: R) -> Self {
        ContextOwner {
            handle: ManuallyDrop::new(Reference(handle)),
            deferred,
            rt,
        }
    }
    pub fn handle(&self) -> NonNull<RealmHandle> {
        self.handle.0
    }
    #[cfg(feature = "futures")]
    pub fn deferred(&self) -> &Deferred {
        &self.deferred
    }
    pub fn rt(&self) -> &R {
        &self.rt
    }
}

// SAFETY: the reference is only given up by who holds the runtime's lock.
#[cfg(feature = "parallel")]
unsafe impl<R: Send> Send for ContextOwner<R> {}
// SAFETY: as above.
#[cfg(feature = "parallel")]
unsafe impl<R: Sync> Sync for ContextOwner<R> {}

impl<R> Drop for ContextOwner<R> {
    fn drop(&mut self) {
        // SAFETY: not used again. The runtime is still alive, as `rt` is.
        self.deferred
            .dispose(unsafe { ManuallyDrop::take(&mut self.handle) });
    }
}
