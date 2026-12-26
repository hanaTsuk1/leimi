use std::{
    any::{Any, TypeId, type_name},
    cell::UnsafeCell,
    future::Future,
    ops::{Deref, DerefMut},
};

use bevy_app::{App, MainScheduleOrder, Plugin, SpawnScene};
use bevy_ecs::{
    change_detection::{DetectChanges, DetectChangesMut},
    component::{Component, Mutable},
    entity::{Entity, EntityHashSet},
    lifecycle::HookContext,
    relationship::RelationshipSourceCollection,
    resource::Resource,
    schedule::{IntoScheduleConfigs, ScheduleLabel, SystemSet},
    system::{Commands, Query, Res, SystemState},
    world::{DeferredWorld, EntityWorldMut, Mut, World, unsafe_world_cell::UnsafeWorldCell},
};

mod handle;

pub use handle::*;

mod async_memo;
pub use async_memo::{
    AsyncFuture, AsyncHandle, AsyncRuntime, AsyncSpawner, AsyncStatus, AsyncTaskHandle, refresh,
};
pub(crate) use async_memo::{AsyncMemo, apply_async_completions};

/// A value stored in a [`Signal`].
///
/// Every value type used by a signal must implement [`PartialEq`]: writes only
/// mark the signal changed when the new value differs from the stored one.
/// Signals with values that intentionally need a different notion of equality
/// can wrap that value in a type that implements `PartialEq` accordingly.
///
/// The trait is implemented automatically for all suitable types. The method
/// is an implementation detail used to compare type-erased values.
pub trait SignalValue: Any + Send + Sync {
    #[doc(hidden)]
    fn value_eq(&self, other: &dyn Any) -> bool;
}

impl<T: Any + Send + Sync + PartialEq> SignalValue for T {
    fn value_eq(&self, other: &dyn Any) -> bool {
        other.downcast_ref::<T>().is_some_and(|other| self == other)
    }
}

#[derive(Component)]
pub struct Signal(Box<dyn SignalValue>);

impl Signal {
    fn set_value_if_changed<T: SignalValue>(&mut self, value: T) -> bool {
        let current = self.get_mut::<T>();
        if current.value_eq(&value) {
            false
        } else {
            *current = value;
            true
        }
    }

    fn replace_boxed_if_changed(&mut self, value: Signal) -> bool {
        let changed = !self.0.value_eq(value.0.as_ref());
        if changed {
            *self = value;
        }
        changed
    }

    #[track_caller]
    pub fn get<T: 'static>(&self) -> &T {
        if let Some(value) = self.try_get() {
            value
        } else {
            panic!("failed to find a signal of type `{}`", type_name::<T>());
        }
    }

    #[track_caller]
    pub fn get_mut<T: 'static>(&mut self) -> &mut T {
        if let Some(value) = self.try_get_mut() {
            value
        } else {
            panic!(
                "failed to find a mutable signal of type `{}`",
                type_name::<T>()
            );
        }
    }

    pub fn try_get<T: 'static>(&self) -> Option<&T> {
        let value = self.0.as_ref();
        (value as &dyn Any).downcast_ref::<T>()
    }

    pub fn try_get_mut<T: 'static>(&mut self) -> Option<&mut T> {
        let value = self.0.as_mut();
        (value as &mut dyn Any).downcast_mut::<T>()
    }
}

pub(crate) trait SignalMutExt {
    fn set_if_changed(&mut self, value: impl SignalValue) -> bool;

    fn set_boxed_if_changed(&mut self, value: Signal) -> bool;
}

impl SignalMutExt for Mut<'_, Signal> {
    fn set_if_changed(&mut self, value: impl SignalValue) -> bool {
        let changed = self.bypass_change_detection().set_value_if_changed(value);
        if changed {
            self.set_changed();
        }
        changed
    }

    fn set_boxed_if_changed(&mut self, value: Signal) -> bool {
        let changed = self
            .bypass_change_detection()
            .replace_boxed_if_changed(value);
        if changed {
            self.set_changed();
        }
        changed
    }
}

pub trait IntoSignal {
    fn into_signal(self) -> Signal;
}

impl<T: SignalValue> IntoSignal for T {
    fn into_signal(self) -> Signal {
        Signal(Box::new(self))
    }
}

#[derive(Component)]
pub struct Effect(FunctionEffect);

impl Deref for Effect {
    type Target = FunctionEffect;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for Effect {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

type EffectFunction = dyn FnMut(EffectContext) + Send + Sync;

pub struct FunctionEffect {
    cb: Box<EffectFunction>,
}

impl FunctionEffect {
    fn new(cb: Box<EffectFunction>) -> Self {
        Self { cb }
    }

    fn run(&mut self, ctx: EffectContext) {
        (self.cb)(ctx)
    }
}

#[derive(Component)]
#[component(on_despawn = on_despawn_memo)]
pub struct Memo(FunctionMemo);

impl Deref for Memo {
    type Target = FunctionMemo;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for Memo {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

fn on_despawn_memo(mut world: DeferredWorld, context: HookContext) {
    if let Some(mut memo_order) = world.get_resource_mut::<MemoOrder>() {
        memo_order.0.retain(|entity| *entity != context.entity);
    }
}

type MemoFunction = dyn (FnMut(EffectContext) -> Signal) + Send + Sync;

pub struct FunctionMemo {
    cb: Box<MemoFunction>,
}

impl FunctionMemo {
    fn new(cb: Box<MemoFunction>) -> Self {
        Self { cb }
    }

    fn run(&mut self, ctx: EffectContext) -> Signal {
        (self.cb)(ctx)
    }
}

#[derive(Resource, Default)]
struct MemoOrder(Vec<Entity>);

#[derive(Component)]
pub struct EffectDependency(EntityHashSet);

pub struct EffectContext<'qw, 'qs, 'cw, 'cs, 'a> {
    signals: Query<'qw, 'qs, &'static mut Signal>,
    entity: Entity,
    commands: UnsafeCell<&'a mut Commands<'cw, 'cs>>,
    unsafe_world: UnsafeWorldCell<'a>,
}

impl<'qw, 'qs, 'cw, 'cs, 'a> EffectContext<'qw, 'qs, 'cw, 'cs, 'a> {
    #[track_caller]
    pub fn get<T: 'static>(&self, entity: Entity) -> &T {
        if let Ok(signal) = self.signals.get(entity) {
            self.manage_relationship(entity);
            signal.get::<T>()
        } else {
            panic!("entity has no signal while calling `get`");
        }
    }

    #[track_caller]
    pub fn set<T: 'static + PartialEq + Clone>(&mut self, entity: Entity, cb: impl Fn(&mut T)) {
        if let Ok(mut signal) = self.signals.get_mut(entity) {
            let value = signal.bypass_change_detection().get_mut::<T>();
            let mut next = value.clone();
            cb(&mut next);
            if next != *value {
                *value = next;
                signal.set_changed();
            }
        } else {
            panic!("entity has no signal while calling `set`");
        }
    }

    /// Replaces a signal value with an owned value, marking the signal changed
    /// only when the value actually changes.
    ///
    /// Unlike [`set`](Self::set), this does not clone the old value. Returns
    /// whether the signal changed.
    #[track_caller]
    pub fn set_to<T: SignalValue>(&mut self, entity: Entity, value: T) -> bool {
        if let Ok(mut signal) = self.signals.get_mut(entity) {
            signal.set_if_changed(value)
        } else {
            panic!("entity has no signal while calling `set_to`");
        }
    }

    /// Mutates a signal without comparing the value and always marks it as
    /// changed, so dependents rerun even when the value stays equal.
    #[track_caller]
    pub fn set_always<T: 'static>(&mut self, entity: Entity, cb: impl FnOnce(&mut T)) {
        if let Ok(mut signal) = self.signals.get_mut(entity) {
            let value = signal.get_mut::<T>();
            cb(value);
        } else {
            panic!("entity has no signal while calling `set_always`");
        }
    }

    /// Marks a signal as changed without reading or writing its value.
    #[track_caller]
    pub fn touch(&mut self, entity: Entity) {
        if let Ok(mut signal) = self.signals.get_mut(entity) {
            signal.set_changed();
        } else {
            panic!("entity has no signal while calling `touch`");
        }
    }

    #[track_caller]
    pub fn get_component<T: Component>(&self, entity: Entity) -> &T {
        if let Some(value) = self.try_get_component(entity) {
            value
        } else {
            panic!("failed to find the `{}` component", type_name::<T>());
        }
    }

    /// Reads a world resource while an effect or memo is running.
    ///
    /// This is the escape hatch for bindings that need world context, such as
    /// loading an asset from a path. Prefer this over exposing the world to
    /// callers.
    #[track_caller]
    pub fn resource<R: Resource>(&self) -> &R {
        if let Some(resource) = self.try_resource() {
            resource
        } else {
            panic!("failed to find the `{}` resource", type_name::<R>());
        }
    }

    pub fn try_resource<R: Resource>(&self) -> Option<&R> {
        unsafe { self.unsafe_world.get_resource::<R>() }
    }

    #[track_caller]
    pub fn try_get_component<T: Component>(&self, entity: Entity) -> Option<&T> {
        if self.is_forbidden_component::<T>() {
            panic!("can not get `{}` component by context", type_name::<T>())
        }
        unsafe { self.unsafe_world.get_entity(entity).ok()?.get::<T>() }
    }

    /// Returns whether `entity` currently exists in the world.
    pub fn entity_exists(&self, entity: Entity) -> bool {
        self.unsafe_world.get_entity(entity).is_ok()
    }

    /// Queues a command to run when this effect's commands are applied.
    ///
    /// This is the escape hatch for structural mutations that need exclusive
    /// world access, such as applying a scene or removing several components
    /// together.
    pub fn queue_command<F>(&mut self, command: F)
    where
        F: FnOnce(&mut World) + Send + 'static,
    {
        unsafe {
            self.commands.as_mut_unchecked().queue(command);
        }
    }

    /// Returns whether `entity` currently has a `T` component.
    #[track_caller]
    pub fn has_component<T: Component>(&self, entity: Entity) -> bool {
        self.try_get_component::<T>(entity).is_some()
    }

    /// Inserts `T` on `entity`.
    ///
    /// The insertion is queued through commands and becomes visible when the
    /// effect's commands are applied, after all effects in the schedule ran.
    ///
    /// # Panics
    /// Panics if `entity` does not exist or if `T` is a reactivity component.
    #[track_caller]
    pub fn insert_component<T: Component>(&mut self, entity: Entity, value: T) {
        self.assert_component_context::<T>("insert");
        assert!(
            self.entity_exists(entity),
            "failed to find the entity while inserting the `{}` component",
            type_name::<T>()
        );
        self.queue_insert_component(entity, value);
    }

    /// Inserts `T` on `entity`, returning `false` if the entity does not exist.
    #[track_caller]
    pub fn try_insert_component<T: Component>(&mut self, entity: Entity, value: T) -> bool {
        self.assert_component_context::<T>("insert");
        if !self.entity_exists(entity) {
            return false;
        }
        self.queue_insert_component(entity, value);
        true
    }

    /// Removes `T` from `entity`.
    ///
    /// The removal is queued through commands and becomes visible when the
    /// effect's commands are applied, after all effects in the schedule ran.
    ///
    /// # Panics
    /// Panics if `entity` does not exist or if `T` is a reactivity component.
    #[track_caller]
    pub fn remove_component<T: Component>(&mut self, entity: Entity) {
        self.assert_component_context::<T>("remove");
        assert!(
            self.entity_exists(entity),
            "failed to find the entity while removing the `{}` component",
            type_name::<T>()
        );
        self.queue_remove_component::<T>(entity);
    }

    /// Removes `T` from `entity`, returning `false` if the entity does not exist.
    #[track_caller]
    pub fn try_remove_component<T: Component>(&mut self, entity: Entity) -> bool {
        self.assert_component_context::<T>("remove");
        if !self.entity_exists(entity) {
            return false;
        }
        self.queue_remove_component::<T>(entity);
        true
    }

    #[track_caller]
    fn assert_component_context<T: Component>(&self, operation: &str) {
        if self.is_forbidden_component::<T>() {
            panic!(
                "can not {operation} `{}` component by context",
                type_name::<T>()
            );
        }
    }

    fn queue_insert_component<T: Component>(&mut self, entity: Entity, value: T) {
        unsafe {
            self.commands
                .as_mut_unchecked()
                .entity(entity)
                .insert(value);
        }
    }

    fn queue_remove_component<T: Component>(&mut self, entity: Entity) {
        unsafe {
            self.commands
                .as_mut_unchecked()
                .entity(entity)
                .remove::<T>();
        }
    }

    #[track_caller]
    pub fn set_component<T: Component<Mutability = Mutable>>(
        &mut self,
        entity: Entity,
        cb: impl FnOnce(&mut T),
    ) {
        if let Some(mut value) = self.try_get_component_mut::<T>(entity) {
            cb(&mut value);
        } else {
            panic!(
                "failed to find the mutable `{}` component",
                type_name::<T>()
            );
        }
    }

    #[track_caller]
    pub fn try_get_component_mut<T: Component<Mutability = Mutable>>(
        &mut self,
        entity: Entity,
    ) -> Option<Mut<'_, T>> {
        if self.is_forbidden_component::<T>() {
            panic!(
                "can not get mutable `{}` component by context",
                type_name::<T>()
            )
        }
        unsafe { self.unsafe_world.get_entity(entity).ok()?.get_mut::<T>() }
    }

    fn manage_relationship(&self, entity: Entity) {
        self.insert_effect_dependency(entity);
    }

    fn insert_effect_dependency(&self, entity: Entity) {
        unsafe {
            self.commands
                .as_mut_unchecked()
                .entity(self.entity)
                .entry::<EffectDependency>()
                .and_modify(move |mut set| {
                    set.0.add(entity);
                })
                .or_insert(EffectDependency(EntityHashSet::from_iter([entity])))
        };
    }

    fn is_forbidden_component<T: Component>(&self) -> bool {
        let target_type_id = TypeId::of::<T>();
        let signal_type_id = TypeId::of::<Signal>();
        let memo_type_id = TypeId::of::<Memo>();
        let async_memo_type_id = TypeId::of::<AsyncMemo>();
        let effect_type_id = TypeId::of::<Effect>();
        let effect_dependency_type_id = TypeId::of::<EffectDependency>();
        let memo_order_type_id = TypeId::of::<MemoOrder>();
        [
            signal_type_id,
            memo_type_id,
            async_memo_type_id,
            effect_type_id,
            effect_dependency_type_id,
            memo_order_type_id,
        ]
        .contains(&target_type_id)
    }
}

type ApplyMemoParams = (
    Res<'static, MemoOrder>,
    Res<'static, AsyncRuntime>,
    Query<'static, 'static, (&'static mut Memo, Option<&'static EffectDependency>)>,
    Query<'static, 'static, (&'static mut AsyncMemo, Option<&'static EffectDependency>)>,
    Query<'static, 'static, &'static mut Signal>,
    Commands<'static, 'static>,
);

fn apply_memo(world: &mut World, system_state: &mut SystemState<ApplyMemoParams>) {
    {
        let unsafe_world = world.as_unsafe_world_cell();
        let (memo_order, runtime, mut memos, mut async_memos, mut signals, mut commands) =
            unsafe { system_state.get_unchecked(unsafe_world).unwrap() };

        for &entity in &memo_order.0 {
            if let Ok((mut memo, effect_dependency)) = memos.get_mut(entity) {
                let changed = if let Some(effect_dependency) = effect_dependency {
                    effect_dependency.0.iter().any(|&entity| {
                        signals
                            .get_mut(entity)
                            .expect("failed to find signal associated with memo")
                            .is_changed()
                    })
                } else {
                    true
                };

                if changed {
                    // Replace the previous dependency set with an empty one before
                    // running. Signal reads during the run add their own entries.
                    // Keeping the component present is what distinguishes "ran with
                    // no dependencies" from "has not run yet": an absent record
                    // means the first run still has to happen, while an empty record
                    // means there is nothing that can trigger another run.
                    commands
                        .entity(entity)
                        .insert(EffectDependency(EntityHashSet::default()));

                    let ctx = EffectContext {
                        signals: signals.reborrow(),
                        entity,
                        commands: UnsafeCell::new(&mut commands),
                        unsafe_world,
                    };

                    let value = memo.run(ctx);

                    if let Ok(mut signal) = signals.get_mut(entity) {
                        signal.set_boxed_if_changed(value);
                    }
                }
            } else if let Ok((mut async_memo, effect_dependency)) = async_memos.get_mut(entity) {
                let changed = if let Some(effect_dependency) = effect_dependency {
                    effect_dependency.0.iter().any(|&entity| {
                        signals
                            .get_mut(entity)
                            .expect("failed to find signal associated with async memo")
                            .is_changed()
                    })
                } else {
                    true
                };

                if changed {
                    commands
                        .entity(entity)
                        .insert(EffectDependency(EntityHashSet::default()));

                    {
                        let mut status = signals
                            .get_mut(entity)
                            .expect("failed to find status signal associated with async memo");
                        async_memo.begin_rerun(&mut status);
                    }

                    let ctx = EffectContext {
                        signals: signals.reborrow(),
                        entity,
                        commands: UnsafeCell::new(&mut commands),
                        unsafe_world,
                    };

                    async_memo.start(ctx, &runtime, entity);
                }
            }
        }
    }

    system_state.apply(world);
}
type ApplyEffectParams = (
    Query<
        'static,
        'static,
        (
            Entity,
            &'static mut Effect,
            Option<&'static EffectDependency>,
        ),
    >,
    Query<'static, 'static, &'static mut Signal>,
    Commands<'static, 'static>,
);

fn apply_effect(world: &mut World, system_state: &mut SystemState<ApplyEffectParams>) {
    {
        let unsafe_world = world.as_unsafe_world_cell();
        let (mut effects, mut signals, mut commands) =
            unsafe { system_state.get_unchecked(unsafe_world).unwrap() };

        for (entity, mut effect, effect_dependency) in &mut effects {
            let changed = if let Some(effect_dependency) = effect_dependency {
                effect_dependency.0.iter().any(|&entity| {
                    signals
                        .get_mut(entity)
                        .expect("failed to find signal associated with effect")
                        .is_changed()
                })
            } else {
                true
            };

            if changed {
                // See `apply_memo`: an empty dependency record records that the
                // computation ran even though it read no signals.
                commands
                    .entity(entity)
                    .insert(EffectDependency(EntityHashSet::default()));

                let ctx = EffectContext {
                    signals: signals.reborrow(),
                    entity,
                    commands: UnsafeCell::new(&mut commands),
                    unsafe_world,
                };

                effect.run(ctx);
            }
        }
    }

    system_state.apply(world);
}

pub trait WorldReactivityExt {
    fn spawn_signal(&mut self, value: impl SignalValue, owner: Entity) -> EntityWorldMut<'_>;

    fn spawn_effect(
        &mut self,
        cb: impl FnMut(EffectContext) + Send + Sync + 'static,
        owner: Entity,
    ) -> EntityWorldMut<'_>;

    fn spawn_memo(
        &mut self,
        cb: impl (FnMut(EffectContext) -> Signal) + Send + Sync + 'static,
        owner: Entity,
    ) -> EntityWorldMut<'_>;

    fn spawn_async_memo<T, E, F, Fut>(
        &mut self,
        function: F,
        handle: &AsyncHandle<T, E>,
        owner: Entity,
    ) -> EntityWorldMut<'_>
    where
        T: SignalValue,
        E: SignalValue,
        F: FnMut(EffectContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T, E>> + Send + 'static;

    fn spawn_owner(&mut self) -> EntityWorldMut<'_>;
}

impl WorldReactivityExt for World {
    fn spawn_signal(&mut self, value: impl SignalValue, owner: Entity) -> EntityWorldMut<'_> {
        let entity = self.spawn(Signal(Box::new(value))).id();
        register_owned(self, owner, entity, OwnedKind::Signal);
        self.entity_mut(entity)
    }

    fn spawn_effect(
        &mut self,
        cb: impl FnMut(EffectContext) + Send + Sync + 'static,
        owner: Entity,
    ) -> EntityWorldMut<'_> {
        let entity = self.spawn(Effect(FunctionEffect::new(Box::new(cb)))).id();
        register_owned(self, owner, entity, OwnedKind::Effect);
        self.entity_mut(entity)
    }

    fn spawn_memo(
        &mut self,
        cb: impl (FnMut(EffectContext) -> Signal) + Send + Sync + 'static,
        owner: Entity,
    ) -> EntityWorldMut<'_> {
        let entity = self.resource_scope(|world, mut memo_order: Mut<MemoOrder>| {
            let entity = world
                .spawn((Memo(FunctionMemo::new(Box::new(cb))), Signal(Box::new(()))))
                .id();
            memo_order.0.push(entity);
            entity
        });
        register_owned(self, owner, entity, OwnedKind::Memo);
        self.entity_mut(entity)
    }

    fn spawn_async_memo<T, E, F, Fut>(
        &mut self,
        function: F,
        handle: &AsyncHandle<T, E>,
        owner: Entity,
    ) -> EntityWorldMut<'_>
    where
        T: SignalValue,
        E: SignalValue,
        F: FnMut(EffectContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T, E>> + Send + 'static,
    {
        let refresh_entity = self.spawn_signal((), owner).id();
        handle.refresh.bind(refresh_entity);

        let entity = self.resource_scope(|world, mut memo_order: Mut<MemoOrder>| {
            let entity = world
                .spawn((
                    AsyncMemo::new(
                        function,
                        handle.value.clone(),
                        handle.refresh.clone(),
                        owner,
                    ),
                    Signal(Box::new(AsyncStatus::<E>::Pending { has_value: false })),
                ))
                .id();
            memo_order.0.push(entity);
            entity
        });
        register_owned(self, owner, entity, OwnedKind::Memo);
        handle.status.bind(entity);
        self.entity_mut(entity)
    }

    fn spawn_owner(&mut self) -> EntityWorldMut<'_> {
        self.spawn(Owner::default())
    }
}

enum OwnedKind {
    Signal,
    Memo,
    Effect,
}

fn register_owned(world: &mut World, owner: Entity, entity: Entity, kind: OwnedKind) {
    let push = |owner: &mut Owner| match kind {
        OwnedKind::Signal => owner.signals.push(entity),
        OwnedKind::Memo => owner.memos.push(entity),
        OwnedKind::Effect => owner.effects.push(entity),
    };
    world
        .entity_mut(owner)
        .entry::<Owner>()
        .and_modify(|mut owner| push(&mut owner))
        .or_insert_with(|| {
            let mut owner = Owner::default();
            push(&mut owner);
            owner
        });
}

#[derive(Component, Default)]
#[component(on_despawn)]
struct Owner {
    signals: Vec<Entity>,
    memos: Vec<Entity>,
    effects: Vec<Entity>,
}

impl Owner {
    fn on_despawn(mut world: DeferredWorld, component_hook: HookContext) {
        let (entities, mut commands) = world.entities_and_commands();

        let owner = entities
            .get(component_hook.entity)
            .unwrap()
            .get::<Owner>()
            .unwrap();

        for signal in &owner.signals {
            commands.entity(*signal).despawn();
        }
        for memo in &owner.memos {
            commands.entity(*memo).despawn();
        }
        for effect in &owner.effects {
            commands.entity(*effect).despawn();
        }
    }
}

/// System set for committing completed async memo tasks.
#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub struct ApplyAsyncSet;

/// System set for memo recomputation.
#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub struct ApplyMemoSet;

/// System set for effect execution.
#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub struct ApplyEffectSet;

pub struct ReactivityPlugin;

/// The schedule in which reactive memos and effects are applied.
///
/// It runs after [`SpawnScene`] and before `PostUpdate`, so changes from
/// effects are visible to UI systems and rendering in the same frame.
#[derive(ScheduleLabel, Debug, Clone, PartialEq, Eq, Hash)]
pub struct ReactivitySchedule;

impl Plugin for ReactivityPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<MemoOrder>()
            .init_resource::<AsyncRuntime>()
            .init_schedule(ReactivitySchedule)
            .configure_sets(
                ReactivitySchedule,
                (ApplyAsyncSet, ApplyMemoSet, ApplyEffectSet).chain(),
            )
            .add_systems(
                ReactivitySchedule,
                (
                    apply_async_completions.in_set(ApplyAsyncSet),
                    apply_memo.in_set(ApplyMemoSet),
                    apply_effect.in_set(ApplyEffectSet),
                ),
            );
        app.world_mut()
            .resource_mut::<MainScheduleOrder>()
            .insert_after(SpawnScene, ReactivitySchedule);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use bevy_app::{PostUpdate, Update};
    use bevy_ecs::system::{ResMut, RunSystemOnce};

    #[derive(Resource, Default)]
    struct Order(Vec<&'static str>);

    #[test]
    fn reactivity_runs_between_update_and_post_update() {
        let mut app = App::new();
        app.add_plugins(ReactivityPlugin).init_resource::<Order>();
        app.add_systems(Update, |mut order: ResMut<Order>| order.0.push("update"));
        app.add_systems(ReactivitySchedule, |mut order: ResMut<Order>| {
            order.0.push("reactive")
        });
        app.add_systems(PostUpdate, |mut order: ResMut<Order>| {
            order.0.push("post_update")
        });

        app.update();

        assert_eq!(
            app.world().resource::<Order>().0,
            ["update", "reactive", "post_update"]
        );
    }

    #[test]
    fn test_conditional_memo() {
        let mut app = App::new();
        app.add_plugins(ReactivityPlugin);
        let world = app.world_mut();
        let owner = world.spawn_owner().id();
        let flag = world.spawn_signal(true, owner).id();
        let count = world.spawn_signal(0u32, owner).id();
        let memo = world
            .spawn_memo(
                move |ctx| {
                    let flag = ctx.get::<bool>(flag);
                    if *flag {
                        (*ctx.get::<u32>(count)).into_signal()
                    } else {
                        0u32.into_signal()
                    }
                },
                owner,
            )
            .id();
        app.update();
        let world = app.world_mut();
        let effect_dependency = world.entity(memo).get::<EffectDependency>().unwrap();
        assert_eq!(effect_dependency.0.len(), 2);

        world
            .entity_mut(flag)
            .modify_component(|signal: &mut Signal| *signal.get_mut() = false);
        app.update();
        let world = app.world_mut();
        let effect_dependency = world.entity(memo).get::<EffectDependency>().unwrap();
        assert_eq!(effect_dependency.0.len(), 1);
    }

    #[derive(Resource, Default)]
    struct NoDependencyRuns {
        memos: AtomicUsize,
        effects: AtomicUsize,
    }

    #[test]
    fn computations_without_dependencies_run_once() {
        let mut app = App::new();
        app.add_plugins(ReactivityPlugin)
            .init_resource::<NoDependencyRuns>();

        let memo = {
            let world = app.world_mut();
            let owner = world.spawn_owner().id();
            let memo = world
                .spawn_memo(
                    move |ctx| {
                        ctx.resource::<NoDependencyRuns>()
                            .memos
                            .fetch_add(1, Ordering::SeqCst);
                        1u32.into_signal()
                    },
                    owner,
                )
                .id();
            world.spawn_effect(
                move |ctx| {
                    ctx.resource::<NoDependencyRuns>()
                        .effects
                        .fetch_add(1, Ordering::SeqCst);
                },
                owner,
            );
            memo
        };

        for _ in 0..3 {
            app.update();
        }

        let runs = app.world().resource::<NoDependencyRuns>();
        assert_eq!(runs.memos.load(Ordering::SeqCst), 1);
        assert_eq!(runs.effects.load(Ordering::SeqCst), 1);
        assert_eq!(
            app.world()
                .entity(memo)
                .get::<Signal>()
                .unwrap()
                .try_get::<u32>(),
            Some(&1)
        );
    }

    #[derive(Resource, Default)]
    struct Runs(AtomicUsize);

    #[test]
    fn set_does_not_notify_when_unchanged() {
        let mut app = App::new();
        app.add_plugins(ReactivityPlugin);
        app.init_resource::<Runs>();

        let (owner, signal_entity) = {
            let world = app.world_mut();
            let owner = world.spawn_owner().id();
            let signal = world.spawn_signal(0u32, owner).id();
            (owner, signal)
        };
        let handle: SignalHandle<u32> = SignalHandle::from_entity(signal_entity);

        let effect_handle = handle.clone();
        app.world_mut().spawn_effect(
            move |ctx| {
                let _ = ctx.get::<u32>(effect_handle.get_entity());
                ctx.resource::<Runs>().0.fetch_add(1, Ordering::SeqCst);
            },
            owner,
        );
        app.update();
        assert_eq!(app.world().resource::<Runs>().0.load(Ordering::SeqCst), 1);

        let setter = handle.clone();
        app.world_mut()
            .run_system_once(move |mut signals: SignalQuery| {
                signals.set(&setter, |value| *value = 0);
            })
            .unwrap();
        app.update();
        assert_eq!(app.world().resource::<Runs>().0.load(Ordering::SeqCst), 1);

        let setter = handle;
        app.world_mut()
            .run_system_once(move |mut signals: SignalQuery| {
                signals.set(&setter, |value| *value = 1);
            })
            .unwrap();
        app.update();
        assert_eq!(app.world().resource::<Runs>().0.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn set_always_and_touch_notify_unchanged_values() {
        let mut app = App::new();
        app.add_plugins(ReactivityPlugin).init_resource::<Runs>();

        let (owner, signal_entity) = {
            let world = app.world_mut();
            let owner = world.spawn_owner().id();
            let signal = world.spawn_signal(0u32, owner).id();
            (owner, signal)
        };
        let handle: SignalHandle<u32> = SignalHandle::from_entity(signal_entity);

        let effect_handle = handle.clone();
        app.world_mut().spawn_effect(
            move |ctx| {
                let _ = ctx.get::<u32>(effect_handle.get_entity());
                ctx.resource::<Runs>().0.fetch_add(1, Ordering::SeqCst);
            },
            owner,
        );
        app.update();
        assert_eq!(app.world().resource::<Runs>().0.load(Ordering::SeqCst), 1);

        let setter = handle.clone();
        app.world_mut()
            .run_system_once(move |mut signals: SignalQuery| {
                signals.set_always(&setter, |value| *value = 0);
            })
            .unwrap();
        app.update();
        assert_eq!(app.world().resource::<Runs>().0.load(Ordering::SeqCst), 2);

        let toucher = handle;
        app.world_mut()
            .run_system_once(move |mut signals: SignalQuery| {
                signals.touch(&toucher);
            })
            .unwrap();
        app.update();
        assert_eq!(app.world().resource::<Runs>().0.load(Ordering::SeqCst), 3);
    }

    #[derive(PartialEq)]
    struct NonClone(u32);

    #[test]
    fn set_to_replaces_without_clone_and_skips_equal_values() {
        let mut app = App::new();
        app.add_plugins(ReactivityPlugin).init_resource::<Runs>();

        let (owner, signal_entity) = {
            let world = app.world_mut();
            let owner = world.spawn_owner().id();
            let signal = world.spawn_signal(NonClone(0), owner).id();
            (owner, signal)
        };
        let handle: SignalHandle<NonClone> = SignalHandle::from_entity(signal_entity);

        let effect_handle = handle.clone();
        app.world_mut().spawn_effect(
            move |ctx| {
                let _ = ctx.get::<NonClone>(effect_handle.get_entity());
                ctx.resource::<Runs>().0.fetch_add(1, Ordering::SeqCst);
            },
            owner,
        );
        app.update();
        assert_eq!(app.world().resource::<Runs>().0.load(Ordering::SeqCst), 1);

        let setter = handle.clone();
        let changed = app
            .world_mut()
            .run_system_once(move |mut signals: SignalQuery| signals.set_to(&setter, NonClone(0)))
            .unwrap();
        assert!(!changed);
        app.update();
        assert_eq!(app.world().resource::<Runs>().0.load(Ordering::SeqCst), 1);

        let setter = handle;
        let changed = app
            .world_mut()
            .run_system_once(move |mut signals: SignalQuery| signals.set_to(&setter, NonClone(1)))
            .unwrap();
        assert!(changed);
        app.update();
        assert_eq!(app.world().resource::<Runs>().0.load(Ordering::SeqCst), 2);
        assert_eq!(
            app.world()
                .entity(signal_entity)
                .get::<Signal>()
                .unwrap()
                .try_get::<NonClone>()
                .unwrap()
                .0,
            1
        );
    }

    #[derive(Resource, Default)]
    struct MemoRuns {
        memos: AtomicUsize,
        effects: AtomicUsize,
    }

    #[test]
    fn memo_does_not_notify_when_output_is_unchanged() {
        let mut app = App::new();
        app.add_plugins(ReactivityPlugin)
            .init_resource::<MemoRuns>();

        let (owner, input, memo) = {
            let world = app.world_mut();
            let owner = world.spawn_owner().id();
            let input = world.spawn_signal(0u32, owner).id();
            let memo = world
                .spawn_memo(
                    move |ctx| {
                        let value = *ctx.get::<u32>(input);
                        ctx.resource::<MemoRuns>()
                            .memos
                            .fetch_add(1, Ordering::SeqCst);
                        (value % 2).into_signal()
                    },
                    owner,
                )
                .id();
            (owner, input, memo)
        };

        let memo_handle = ReadSignalHandle::<u32>::from_entity(memo);
        app.world_mut().spawn_effect(
            move |ctx| {
                let _ = *memo_handle.get(&ctx);
                ctx.resource::<MemoRuns>()
                    .effects
                    .fetch_add(1, Ordering::SeqCst);
            },
            owner,
        );

        app.update();
        {
            let runs = app.world().resource::<MemoRuns>();
            assert_eq!(runs.memos.load(Ordering::SeqCst), 1);
            assert_eq!(runs.effects.load(Ordering::SeqCst), 1);
        }

        let setter = SignalHandle::<u32>::from_entity(input);
        app.world_mut()
            .run_system_once(move |mut signals: SignalQuery| {
                signals.set(&setter, |value| *value = 2);
            })
            .unwrap();
        app.update();
        {
            let runs = app.world().resource::<MemoRuns>();
            assert_eq!(runs.memos.load(Ordering::SeqCst), 2);
            assert_eq!(runs.effects.load(Ordering::SeqCst), 1);
        }

        let setter = SignalHandle::<u32>::from_entity(input);
        app.world_mut()
            .run_system_once(move |mut signals: SignalQuery| {
                signals.set(&setter, |value| *value = 3);
            })
            .unwrap();
        app.update();
        {
            let runs = app.world().resource::<MemoRuns>();
            assert_eq!(runs.memos.load(Ordering::SeqCst), 3);
            assert_eq!(runs.effects.load(Ordering::SeqCst), 2);
        }
    }

    #[test]
    #[should_panic(expected = "can not get `leimi_reactivity::Signal` component by context")]
    fn test_get_forbidden_component() {
        let mut app = App::new();
        app.add_plugins(ReactivityPlugin);
        let world = app.world_mut();
        let owner = world.spawn_owner().id();
        let count = world.spawn_signal(0u32, owner).id();
        world.spawn_effect(
            move |ctx| {
                ctx.get_component::<Signal>(count);
            },
            owner,
        );
        app.update();
    }

    #[test]
    fn test_despawn_owner() {
        let mut app = App::new();
        app.add_plugins(ReactivityPlugin);
        let world = app.world_mut();
        let owner = world.spawn_owner().id();
        let count = world.spawn_signal(0u32, owner).id();
        let memo = world
            .spawn_memo(move |ctx| (*ctx.get::<u32>(count)).into_signal(), owner)
            .id();
        world.spawn_effect(
            move |ctx| {
                ctx.get::<u32>(memo);
            },
            owner,
        );
        let world = app.world_mut();
        assert_eq!(world.query::<&Signal>().iter(world).count(), 2);
        assert_eq!(world.query::<&Memo>().iter(world).count(), 1);
        assert_eq!(world.query::<&Effect>().iter(world).count(), 1);

        world.entity_mut(owner).despawn();
        world.flush();
        assert_eq!(world.query::<&Signal>().iter(world).count(), 0);
        assert_eq!(world.query::<&Memo>().iter(world).count(), 0);
        assert_eq!(world.query::<&Effect>().iter(world).count(), 0);
        assert!(world.resource::<MemoOrder>().0.is_empty());
    }
}
