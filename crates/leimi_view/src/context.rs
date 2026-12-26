use std::{
    any::{Any, type_name},
    cell::RefCell,
    collections::HashMap,
    marker::PhantomData,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use bevy_ecs::component::Component;

use crate::view::with_current_builder;

static NEXT_CONTEXT_KEY: AtomicU64 = AtomicU64::new(1);

/// A key used to look up a context value provided by an ancestor view.
///
/// Handles are independent of the value type's identity: two handles for the
/// same `T` identify two different contexts. Clone a handle to share it.
pub struct ContextHandle<T> {
    key: u64,
    marker: PhantomData<fn(T) -> T>,
}

impl<T> Clone for ContextHandle<T> {
    fn clone(&self) -> Self {
        Self {
            key: self.key,
            marker: PhantomData,
        }
    }
}

impl<T> ContextHandle<T> {
    /// Declares a new context key.
    ///
    /// The key does not hold a value. Provide one from a view recipe with
    /// [`provide_context`].
    pub fn new() -> Self {
        Self {
            key: NEXT_CONTEXT_KEY.fetch_add(1, Ordering::Relaxed),
            marker: PhantomData,
        }
    }

    pub(crate) fn key(&self) -> u64 {
        self.key
    }
}

impl<T> Default for ContextHandle<T> {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) struct ContextScope {
    parent: Option<Arc<ContextScope>>,
    values: HashMap<u64, Box<dyn Any + Send + Sync>>,
}

impl ContextScope {
    fn lookup<T: Clone + 'static>(&self, key: u64) -> Option<T> {
        let mut current = Some(self);
        while let Some(scope) = current {
            if let Some(value) = scope.values.get(&key) {
                return Some(clone_context_value(value.as_ref()));
            }
            current = scope.parent.as_deref();
        }
        None
    }
}

fn clone_context_value<T: Clone + 'static>(value: &(dyn Any + Send + Sync)) -> T {
    value
        .downcast_ref::<T>()
        .unwrap_or_else(|| {
            panic!(
                "context value type mismatch: expected `{}`",
                type_name::<T>()
            )
        })
        .clone()
}

/// Context values provided while a view recipe is running.
#[derive(Default)]
pub(crate) struct ContextFrame {
    parent: Option<Arc<ContextScope>>,
    values: HashMap<u64, Box<dyn Any + Send + Sync>>,
}

impl ContextFrame {
    pub(crate) fn new(parent: Option<Arc<ContextScope>>) -> Self {
        Self {
            parent,
            values: HashMap::new(),
        }
    }

    #[track_caller]
    pub(crate) fn provide<T: Clone + Send + Sync + 'static>(
        &mut self,
        handle: &ContextHandle<T>,
        value: T,
    ) {
        let key = handle.key();
        if self.values.contains_key(&key) {
            panic!(
                "context #{} of type `{}` is already provided in this view; provide it in a child \
                 view to override it",
                key,
                type_name::<T>()
            );
        }
        self.values.insert(key, Box::new(value));
    }

    pub(crate) fn lookup<T: Clone + 'static>(&self, handle: &ContextHandle<T>) -> Option<T> {
        let key = handle.key();
        if let Some(value) = self.values.get(&key) {
            return Some(clone_context_value(value.as_ref()));
        }
        self.parent.as_ref()?.lookup(key)
    }

    pub(crate) fn into_scope(self) -> Option<Arc<ContextScope>> {
        if self.values.is_empty() {
            self.parent
        } else {
            Some(Arc::new(ContextScope {
                parent: self.parent,
                values: self.values,
            }))
        }
    }
}

/// The effective context scope of one view instance.
#[derive(Component)]
pub(crate) struct ViewContextScope(pub(crate) Arc<ContextScope>);

thread_local! {
    static CURRENT_CONTEXT_PARENT: RefCell<Vec<Option<Arc<ContextScope>>>> =
        const { RefCell::new(Vec::new()) };
}

pub(crate) fn current_context_parent() -> Option<Arc<ContextScope>> {
    CURRENT_CONTEXT_PARENT.with(|stack| stack.borrow().last().cloned().flatten())
}

pub(crate) fn with_context_parent<R>(
    parent: Option<Arc<ContextScope>>,
    function: impl FnOnce() -> R,
) -> R {
    CURRENT_CONTEXT_PARENT.with(|stack| stack.borrow_mut().push(parent));
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            CURRENT_CONTEXT_PARENT.with(|stack| {
                stack.borrow_mut().pop();
            });
        }
    }

    let _guard = Guard;
    function()
}

/// Provides `value` for `handle` in the current view and its descendants.
///
/// Must be called while a view recipe is running. Providing the same handle
/// twice in one view is an error; provide it in a child view to override an
/// inherited value.
#[track_caller]
pub fn provide_context<T: Clone + Send + Sync + 'static>(handle: &ContextHandle<T>, value: T) {
    with_current_builder(|builder| builder.provide_context(handle, value));
}

/// Declares a new context and provides `value` in the current view.
///
/// Equivalent to [`ContextHandle::new`] followed by [`provide_context`].
#[track_caller]
pub fn context<T: Clone + Send + Sync + 'static>(value: T) -> ContextHandle<T> {
    let handle = ContextHandle::new();
    provide_context(&handle, value);
    handle
}

/// Returns the nearest provided value for `handle`.
///
/// Must be called while a view recipe is running. Providers declared earlier
/// in the current recipe are checked first, followed by providers in ancestor
/// views. Child views always see all providers declared by the parent recipe.
///
/// # Panics
/// Panics when no value is provided for `handle` in the current view or any
/// ancestor view.
#[track_caller]
pub fn use_context<T: Clone + Send + Sync + 'static>(handle: &ContextHandle<T>) -> T {
    try_use_context(handle).unwrap_or_else(|| {
        panic!(
            "no provider for context #{} of type `{}`; call `provide_context` in this view or an \
             ancestor view",
            handle.key(),
            type_name::<T>()
        )
    })
}

/// Like [`use_context`], but returns `None` when no provider is available.
///
/// Must be called while a view recipe is running.
#[track_caller]
pub fn try_use_context<T: Clone + Send + Sync + 'static>(handle: &ContextHandle<T>) -> Option<T> {
    with_current_builder(|builder| builder.lookup_context(handle))
}
