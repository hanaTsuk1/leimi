//! Composable declarations for reactive state and view behaviors.
//!
//! A recipe builds its declarations while a [`ComposeBuilder`] is active.
//! [`enter`] activates a builder for the current thread, and the recipe owner
//! takes it back after the recipe finishes. Declarations are not spawned until
//! the owner materializes them, so every spawned view gets independent state.

use std::cell::RefCell;

use bevy_ecs::{entity::Entity, world::World};
use leimi_reactivity::{
    EffectContext, IntoSignal, ReadSignalHandle, SignalHandle, SignalValue, WorldReactivityExt,
};

type Declaration = Box<dyn FnOnce(&mut World, Entity) + Send + 'static>;

/// Collects declarations while a recipe runs.
///
/// Signals and memos are materialized before the scene is applied, while
/// effects are materialized after it. Nothing is spawned until the view is
/// actually spawned, so every spawn gets its own independent state.
#[derive(Default)]
pub struct ComposeBuilder {
    state: Vec<Declaration>,
    effects: Vec<Declaration>,
}

impl ComposeBuilder {
    pub fn signal<T: SignalValue>(&mut self, value: T) -> SignalHandle<T> {
        let handle = SignalHandle::new();
        let bound = handle.clone();
        self.state.push(Box::new(move |world, owner| {
            let entity = world.spawn_signal(value, owner).id();
            bound.bind(entity);
        }));
        handle
    }

    pub fn memo<T: SignalValue, F>(&mut self, mut function: F) -> ReadSignalHandle<T>
    where
        F: FnMut(EffectContext) -> T + Send + Sync + 'static,
    {
        let handle = ReadSignalHandle::new();
        let bound = handle.clone();
        self.state.push(Box::new(move |world, owner| {
            let entity = world
                .spawn_memo(move |ctx| function(ctx).into_signal(), owner)
                .id();
            bound.bind(entity);
        }));
        handle
    }

    pub fn effect<F>(&mut self, function: F)
    where
        F: FnMut(EffectContext) + Send + Sync + 'static,
    {
        self.effects.push(Box::new(move |world, owner| {
            world.spawn_effect(function, owner);
        }));
    }

    /// Spawns the declared state before the scene is applied.
    pub fn materialize_state(&mut self, world: &mut World, owner: Entity) {
        for declaration in self.state.drain(..) {
            declaration(world, owner);
        }
    }

    /// Spawns the declared effects after the scene is applied.
    pub fn materialize_effects(&mut self, world: &mut World, owner: Entity) {
        for declaration in self.effects.drain(..) {
            declaration(world, owner);
        }
    }
}

thread_local! {
    static CURRENT_COMPOSE: RefCell<Option<ComposeBuilder>> = const { RefCell::new(None) };
}

/// Clears the active declaration context when a recipe unwinds or finishes.
pub struct ComposeGuard;

impl Drop for ComposeGuard {
    fn drop(&mut self) {
        CURRENT_COMPOSE.with(|slot| {
            *slot.borrow_mut() = None;
        });
    }
}

/// Activates a fresh declaration context on the current thread.
///
/// # Panics
/// Panics when another declaration context is already active.
pub fn enter() -> ComposeGuard {
    CURRENT_COMPOSE.with(|slot| {
        let mut slot = slot.borrow_mut();
        assert!(
            slot.is_none(),
            "nested compose contexts are not supported; child views should be spawned after the parent recipe"
        );
        *slot = Some(ComposeBuilder::default());
    });
    ComposeGuard
}

/// Takes the active declaration builder out of the current thread.
///
/// The caller must hold the [`ComposeGuard`] returned by [`enter`].
#[track_caller]
pub fn take() -> ComposeBuilder {
    CURRENT_COMPOSE.with(|slot| {
        slot.borrow_mut()
            .take()
            .expect("compose context is not active; call this inside a recipe")
    })
}

fn with_current_builder<R>(function: impl FnOnce(&mut ComposeBuilder) -> R) -> R {
    CURRENT_COMPOSE.with(|slot| {
        let mut slot = slot.borrow_mut();
        let builder = slot
            .as_mut()
            .expect("compose context is not active; call this inside a recipe");
        function(builder)
    })
}

/// Declares a signal and returns its handle.
///
/// Must be called while a declaration context is active.
pub fn signal<T: SignalValue>(value: T) -> SignalHandle<T> {
    with_current_builder(|builder| builder.signal(value))
}

/// Declares a memo and returns its read-only handle.
///
/// Must be called while a declaration context is active.
pub fn memo<T: SignalValue, F>(function: F) -> ReadSignalHandle<T>
where
    F: FnMut(EffectContext) -> T + Send + Sync + 'static,
{
    with_current_builder(|builder| builder.memo(function))
}

/// Declares an effect.
///
/// Must be called while a declaration context is active.
pub fn effect<F>(function: F)
where
    F: FnMut(EffectContext) + Send + Sync + 'static,
{
    with_current_builder(|builder| builder.effect(function));
}
