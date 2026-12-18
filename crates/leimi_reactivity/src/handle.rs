use std::{
    marker::PhantomData,
    sync::{Arc, OnceLock},
};

use bevy_ecs::entity::Entity;

use crate::EffectContext;

/// A cloneable reference to an entity that may not exist yet.
///
/// The handle is bound exactly once. [`get_entity`](Self::get_entity) panics
/// when it is not bound yet, while [`try_get_entity`](Self::try_get_entity)
/// returns `None`.
#[derive(Clone, Default)]
pub struct EntityHandle(Arc<OnceLock<Entity>>);

impl EntityHandle {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_entity(entity: Entity) -> Self {
        let handle = Self::new();
        handle.bind(entity);
        handle
    }

    /// Binds this handle to `entity`.
    ///
    /// # Panics
    /// Panics if the handle is already bound to another entity.
    #[track_caller]
    pub fn bind(&self, entity: Entity) {
        assert!(
            self.0.set(entity).is_ok(),
            "entity handle is already bound to {:?}",
            self.0.get()
        );
    }

    #[track_caller]
    pub fn get_entity(&self) -> Entity {
        self.0
            .get()
            .copied()
            .expect("entity handle is not bound yet")
    }

    pub fn try_get_entity(&self) -> Option<Entity> {
        self.0.get().copied()
    }
}

/// A typed handle to a [`Signal`](crate::Signal) entity.
///
/// Handles are created before the signal entity exists and are bound when the
/// signal is spawned. Reading the value still goes through [`EffectContext`],
/// because that is where dependency tracking happens.
pub struct SignalHandle<T> {
    entity: EntityHandle,
    marker: PhantomData<fn() -> T>,
}

impl<T> Clone for SignalHandle<T> {
    fn clone(&self) -> Self {
        Self {
            entity: self.entity.clone(),
            marker: PhantomData,
        }
    }
}

impl<T> Default for SignalHandle<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> SignalHandle<T> {
    pub fn new() -> Self {
        Self {
            entity: EntityHandle::new(),
            marker: PhantomData,
        }
    }

    pub fn from_entity(entity: Entity) -> Self {
        Self {
            entity: EntityHandle::from_entity(entity),
            marker: PhantomData,
        }
    }

    /// Binds this handle to `entity`.
    ///
    /// # Panics
    /// Panics if the handle is already bound to another entity.
    #[track_caller]
    pub fn bind(&self, entity: Entity) {
        self.entity.bind(entity);
    }

    #[track_caller]
    pub fn get_entity(&self) -> Entity {
        self.entity.get_entity()
    }

    pub fn try_get_entity(&self) -> Option<Entity> {
        self.entity.try_get_entity()
    }
}

impl<T: 'static> SignalHandle<T> {
    /// Reads the signal value and registers it as a dependency of the
    /// currently running effect or memo.
    #[track_caller]
    pub fn get<'ctx>(&self, ctx: &'ctx EffectContext) -> &'ctx T {
        ctx.get(self.get_entity())
    }

    /// Mutates the signal value.
    #[track_caller]
    pub fn set(&self, ctx: &mut EffectContext, function: impl Fn(&mut T)) {
        ctx.set(self.get_entity(), function);
    }
}
