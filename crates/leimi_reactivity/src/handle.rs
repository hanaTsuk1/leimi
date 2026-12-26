use std::{
    marker::PhantomData,
    sync::{Arc, OnceLock},
};

use bevy_ecs::{
    change_detection::{ComponentTicks, DetectChangesMut},
    entity::Entity,
    system::{Query, SystemParam},
    world::World,
};

use crate::{EffectContext, Signal, SignalMutExt, SignalValue};

/// Reading a reactive value through an [`EffectContext`].
///
/// This is the common interface shared by [`SignalHandle`] and
/// [`ReadSignalHandle`].
///
pub trait ReactiveValue<T> {
    fn get<'ctx>(&self, ctx: &'ctx EffectContext) -> &'ctx T;
}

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

    /// Returns the entity bound to this signal handle.
    #[track_caller]
    pub fn get_entity(&self) -> Entity {
        self.entity.get_entity()
    }

    /// Returns the bound entity, if this handle has been bound.
    pub fn try_get_entity(&self) -> Option<Entity> {
        self.entity.try_get_entity()
    }

    /// Returns a read-only handle to the same signal.
    pub fn read(&self) -> ReadSignalHandle<T> {
        ReadSignalHandle {
            entity: self.entity.clone(),
            marker: PhantomData,
        }
    }
}

impl<T> From<SignalHandle<T>> for ReadSignalHandle<T> {
    fn from(handle: SignalHandle<T>) -> Self {
        handle.read()
    }
}

impl<T: 'static> SignalHandle<T> {
    /// Reads the signal value and registers it as a dependency of the
    /// currently running effect or memo.
    #[track_caller]
    pub fn get<'ctx>(&self, ctx: &'ctx EffectContext) -> &'ctx T {
        ctx.get(self.get_entity())
    }

    /// Mutates the signal value, marking the signal changed only when the
    /// value actually changes.
    #[track_caller]
    pub fn set(&self, ctx: &mut EffectContext, function: impl Fn(&mut T))
    where
        T: PartialEq + Clone,
    {
        ctx.set(self.get_entity(), function);
    }

    /// Replaces the signal value with an owned value, marking the signal
    /// changed only when the value actually changes.
    ///
    /// Unlike [`set`](Self::set), this does not clone the old value. Returns
    /// whether the signal changed.
    #[track_caller]
    pub fn set_to(&self, ctx: &mut EffectContext, value: T) -> bool
    where
        T: SignalValue,
    {
        ctx.set_to(self.get_entity(), value)
    }

    /// Mutates the signal value without comparing it and always marks the
    /// signal changed.
    #[track_caller]
    pub fn set_always(&self, ctx: &mut EffectContext, function: impl FnOnce(&mut T)) {
        ctx.set_always(self.get_entity(), function);
    }

    /// Marks the signal changed without reading or writing its value.
    #[track_caller]
    pub fn touch(&self, ctx: &mut EffectContext) {
        ctx.touch(self.get_entity());
    }

    /// Mutates the signal value directly through the world.
    ///
    /// The signal is marked changed only when the value actually changes.
    ///
    /// Returns `false` when the handle is unbound or the signal entity no
    /// longer exists.
    #[track_caller]
    pub fn try_set_world(&self, world: &mut World, function: impl FnOnce(&mut T)) -> bool
    where
        T: PartialEq + Clone,
    {
        let Some(entity) = self.try_get_entity() else {
            return false;
        };
        let Some(mut signal) = world.get_mut::<Signal>(entity) else {
            return false;
        };
        let value = signal.bypass_change_detection().get_mut::<T>();
        let mut next = value.clone();
        function(&mut next);
        if next != *value {
            *value = next;
            signal.set_changed();
        }
        true
    }

    /// Replaces the signal value with an owned value directly through the
    /// world.
    ///
    /// The signal is marked changed only when the value actually changes.
    ///
    /// Returns `false` when the handle is unbound or the signal entity no
    /// longer exists.
    #[track_caller]
    pub fn try_set_to_world(&self, world: &mut World, value: T) -> bool
    where
        T: SignalValue,
    {
        let Some(entity) = self.try_get_entity() else {
            return false;
        };
        let Some(mut signal) = world.get_mut::<Signal>(entity) else {
            return false;
        };
        signal.set_if_changed(value);
        true
    }
}

impl<T: 'static> ReactiveValue<T> for SignalHandle<T> {
    fn get<'ctx>(&self, ctx: &'ctx EffectContext) -> &'ctx T {
        SignalHandle::get(self, ctx)
    }
}

/// A typed read-only handle to a reactive value entity.
///
/// This handle is returned by memos and by list item props. It can read a
/// value through [`EffectContext`] or [`peek`](Self::peek), but it cannot write
/// to it. Use [`SignalHandle`] when a view needs to mutate a value.
pub struct ReadSignalHandle<T> {
    entity: EntityHandle,
    marker: PhantomData<fn() -> T>,
}

impl<T> Clone for ReadSignalHandle<T> {
    fn clone(&self) -> Self {
        Self {
            entity: self.entity.clone(),
            marker: PhantomData,
        }
    }
}

impl<T> Default for ReadSignalHandle<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> ReadSignalHandle<T> {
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

    /// Returns the entity bound to this signal handle.
    #[track_caller]
    pub fn get_entity(&self) -> Entity {
        self.entity.get_entity()
    }

    /// Returns the bound entity, if this handle has been bound.
    pub fn try_get_entity(&self) -> Option<Entity> {
        self.entity.try_get_entity()
    }
}

impl<T: 'static> ReadSignalHandle<T> {
    /// Reads the value and registers it as a dependency of the currently
    /// running effect or memo.
    #[track_caller]
    pub fn get<'ctx>(&self, ctx: &'ctx EffectContext) -> &'ctx T {
        ctx.get(self.get_entity())
    }

    /// Reads the current value outside of a reactive context.
    pub fn peek<'a>(&self, world: &'a World) -> Option<&'a T> {
        let entity = self.try_get_entity()?;
        world.get::<Signal>(entity)?.try_get::<T>()
    }

    /// Reads the current value together with the component's change ticks.
    ///
    /// This is intended for runtime reconcilers that want to skip work when the
    /// underlying signal has not changed.
    pub fn peek_with_change<'a>(&self, world: &'a World) -> Option<(&'a T, ComponentTicks)> {
        let entity = self.try_get_entity()?;
        let ticks = world.entity(entity).get_change_ticks::<Signal>()?;
        let value = world.get::<Signal>(entity)?.try_get::<T>()?;
        Some((value, ticks))
    }
}

impl<T: 'static> ReactiveValue<T> for ReadSignalHandle<T> {
    fn get<'ctx>(&self, ctx: &'ctx EffectContext) -> &'ctx T {
        ReadSignalHandle::get(self, ctx)
    }
}

/// Provides the entity associated with a signal handle.
///
/// This trait lets query parameters accept both writable and read-only
/// handles.
pub trait HandleEntity<T> {
    /// Returns the bound signal entity.
    #[track_caller]
    fn get_entity(&self) -> Entity;

    /// Returns the bound signal entity, if the handle has been bound.
    fn try_get_entity(&self) -> Option<Entity>;
}

impl<T> HandleEntity<T> for SignalHandle<T> {
    #[track_caller]
    fn get_entity(&self) -> Entity {
        self.entity.get_entity()
    }

    fn try_get_entity(&self) -> Option<Entity> {
        self.entity.try_get_entity()
    }
}

impl<T> HandleEntity<T> for ReadSignalHandle<T> {
    #[track_caller]
    fn get_entity(&self) -> Entity {
        self.entity.get_entity()
    }

    fn try_get_entity(&self) -> Option<Entity> {
        self.entity.try_get_entity()
    }
}

impl<T, H: HandleEntity<T> + ?Sized> HandleEntity<T> for &H {
    #[track_caller]
    fn get_entity(&self) -> Entity {
        HandleEntity::get_entity(*self)
    }

    fn try_get_entity(&self) -> Option<Entity> {
        HandleEntity::try_get_entity(*self)
    }
}

/// A system parameter for reading and writing signal values.
#[derive(SystemParam)]
pub struct SignalQuery<'w, 's> {
    query: Query<'w, 's, &'static mut Signal>,
}

/// A read-only system parameter for reading signal values.
#[derive(SystemParam)]
pub struct ReadSignalQuery<'w, 's> {
    query: Query<'w, 's, &'static Signal>,
}

impl<'w, 's> SignalQuery<'w, 's> {
    /// Mutates the value associated with `handle`, marking the signal changed
    /// only when the value actually changes.
    #[track_caller]
    pub fn set<T: 'static + PartialEq + Clone>(
        &mut self,
        handle: &SignalHandle<T>,
        cb: impl FnOnce(&mut T),
    ) {
        let mut signal = self
            .query
            .get_mut(handle.get_entity())
            .expect("signal handle must point to a live signal entity");
        let value = signal.bypass_change_detection().get_mut::<T>();
        let mut next = value.clone();
        cb(&mut next);
        if next != *value {
            *value = next;
            signal.set_changed();
        }
    }

    /// Mutates the value associated with `handle` without comparing it and
    /// always marks the signal changed.
    #[track_caller]
    pub fn set_always<T: 'static>(&mut self, handle: &SignalHandle<T>, cb: impl FnOnce(&mut T)) {
        let mut signal = self
            .query
            .get_mut(handle.get_entity())
            .expect("signal handle must point to a live signal entity");
        let value = signal.get_mut::<T>();
        cb(value);
    }

    /// Replaces the value associated with `handle` with an owned value,
    /// marking the signal changed only when the value actually changes.
    ///
    /// Unlike [`set`](Self::set), this does not clone the old value. Returns
    /// whether the signal changed.
    #[track_caller]
    pub fn set_to<T: SignalValue>(&mut self, handle: &SignalHandle<T>, value: T) -> bool {
        let mut signal = self
            .query
            .get_mut(handle.get_entity())
            .expect("signal handle must point to a live signal entity");
        signal.set_if_changed(value)
    }

    /// Marks the signal associated with `handle` as changed without reading or
    /// writing its value.
    #[track_caller]
    pub fn touch<T: 'static>(&mut self, handle: &impl HandleEntity<T>) {
        let mut signal = self
            .query
            .get_mut(handle.get_entity())
            .expect("signal handle must point to a live signal entity");
        signal.set_changed();
    }

    /// Reads the value associated with `handle` without registering a reactive dependency.
    #[track_caller]
    pub fn get<T: 'static>(&self, handle: &impl HandleEntity<T>) -> &T {
        let signal = self
            .query
            .get(handle.get_entity())
            .expect("signal handle must point to a live signal entity");
        signal.get::<T>()
    }
}

impl<'w, 's> ReadSignalQuery<'w, 's> {
    /// Reads the value associated with `handle` without registering a reactive dependency.
    #[track_caller]
    pub fn get<T: 'static>(&self, handle: &impl HandleEntity<T>) -> &T {
        let signal = self
            .query
            .get(handle.get_entity())
            .expect("signal handle must point to a live signal entity");
        signal.get::<T>()
    }
}
