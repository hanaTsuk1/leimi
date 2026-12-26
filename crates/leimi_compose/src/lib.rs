//! Composable declarations for reactive state and view behaviors.
//!
//! A recipe builds its declarations while a [`ComposeBuilder`] is active.
//! [`enter`] activates a builder for the current thread, and the recipe owner
//! takes it back after the recipe finishes. Declarations are not spawned until
//! the owner materializes them, so every spawned view gets independent state.

use std::{
    cell::RefCell,
    collections::HashSet,
    future::Future,
    marker::PhantomData,
    sync::{Arc, Mutex},
};

use bevy_app::{App, Plugin};
use bevy_ecs::{
    component::Component,
    entity::{Entities, Entity},
    lifecycle::HookContext,
    observer::{IntoEntityObserver, IntoObserver},
    resource::Resource,
    schedule::{InternedScheduleLabel, IntoScheduleConfigs, ScheduleLabel, SystemSet},
    system::{Commands, In, IntoSystem, SystemId, SystemParam},
    world::{DeferredWorld, World},
};
use leimi_reactivity::{
    AsyncHandle, EffectContext, EntityHandle, IntoSignal, ReadSignalHandle, SignalHandle,
    SignalValue, WorldReactivityExt,
};

type Declaration = Box<dyn FnOnce(&mut World, Entity) + Send + 'static>;
mod source;
pub use source::{component_signal, resource_signal};
mod selector;
pub use selector::*;
type Cleanup = Box<dyn FnOnce(&mut World) + Send + 'static>;

/// Runs cleanup callbacks when the view owner is despawned.
#[derive(Component)]
#[component(on_despawn = run_scope_cleanup)]
struct ScopeCleanup {
    callbacks: Arc<Mutex<Vec<Cleanup>>>,
}

fn run_scope_cleanup(mut world: DeferredWorld, context: HookContext) {
    let Some(callbacks) = world
        .get::<ScopeCleanup>(context.entity)
        .map(|cleanup| cleanup.callbacks.clone())
    else {
        return;
    };

    world.commands().queue(move |world: &mut World| {
        let callbacks = std::mem::take(&mut *callbacks.lock().unwrap());
        for callback in callbacks.into_iter().rev() {
            callback(world);
        }
    });
}

pub(crate) fn add_scope_cleanup(world: &mut World, owner: Entity, cleanup: Cleanup) {
    if let Some(scope) = world.get::<ScopeCleanup>(owner) {
        scope.callbacks.lock().unwrap().push(cleanup);
        return;
    }

    world.entity_mut(owner).insert(ScopeCleanup {
        callbacks: Arc::new(Mutex::new(vec![cleanup])),
    });
}

/// A typed handle to a view-owned operation handler system.
pub struct Operation<T> {
    entity: EntityHandle,
    marker: PhantomData<fn(T)>,
}

impl<T> Clone for Operation<T> {
    fn clone(&self) -> Self {
        Self {
            entity: self.entity.clone(),
            marker: PhantomData,
        }
    }
}

impl<T> Operation<T> {
    fn new() -> Self {
        Self {
            entity: EntityHandle::new(),
            marker: PhantomData,
        }
    }

    fn bind(&self, entity: Entity) {
        self.entity.bind(entity);
    }
}

/// Sends operations from a system or observer.
#[derive(SystemParam)]
pub struct Operations<'w, 's> {
    commands: Commands<'w, 's>,
    entities: &'w Entities,
}

impl Operations<'_, '_> {
    /// Sends one request to the operation's handler system.
    ///
    /// Every send queues a separate handler invocation, in order. The handler
    /// runs when the sending system's commands are flushed.
    ///
    /// # Panics
    /// Panics if the operation has not been bound or its target was despawned.
    #[track_caller]
    pub fn send<T: Send + Sync + 'static>(&mut self, operation: &Operation<T>, request: T) {
        let entity = operation.entity.try_get_entity().unwrap_or_else(|| {
            panic!("operation target is not bound; the view has not been spawned yet")
        });
        if !self.entities.contains(entity) {
            panic!("operation target entity {entity:?} has been despawned");
        }

        self.commands.queue(move |world: &mut World| {
            if world.get_entity(entity).is_err() {
                panic!("operation target entity {entity:?} was despawned before its request ran");
            }
            world
                .run_system_with(SystemId::<In<T>, ()>::from_entity(entity), request)
                .unwrap_or_else(|error| panic!("operation handler failed: {error:?}"));
        });
    }
}

/// Ties entities created for a declaration to the view owner that created
/// them. Despawning the owner despawns these entities too.
#[derive(Component)]
#[relationship(relationship_target = ScopeMembers)]
struct ScopeMemberOf(Entity);

#[derive(Component, Default)]
#[relationship_target(relationship = ScopeMemberOf, linked_spawn)]
struct ScopeMembers(Vec<Entity>);

/// Marks a registered system that should run from a scoped system driver.
#[derive(Component)]
struct ScopedSystem {
    schedule: InternedScheduleLabel,
}

/// Records the schedules that have a scoped system driver installed.
#[derive(Resource, Default)]
struct ScopedSystemDrivers(HashSet<InternedScheduleLabel>);

/// System set containing a schedule's scoped system driver.
///
/// Configure ordering relative to this set to control where scoped systems run
/// within their schedule.
#[derive(SystemSet, Clone, Debug, PartialEq, Eq, Hash)]
pub struct ScopedSystemSet;

/// Installs a driver that runs scoped systems declared for `schedule`.
///
/// Standard schedules are installed by [`ComposePlugin`] when their matching
/// `schedule-*` feature is enabled. Call this function for a custom schedule.
pub fn add_scoped_system_driver<L: ScheduleLabel>(app: &mut App, schedule: L) {
    let label = schedule.intern();
    app.init_resource::<ScopedSystemDrivers>();
    if !app
        .world_mut()
        .resource_mut::<ScopedSystemDrivers>()
        .0
        .insert(label)
    {
        return;
    }

    app.add_systems(
        schedule,
        (move |world: &mut World| run_scoped_systems(world, label)).in_set(ScopedSystemSet),
    );
}

fn run_scoped_systems(world: &mut World, schedule: InternedScheduleLabel) {
    let entities: Vec<Entity> = {
        let mut query = world.query::<(Entity, &ScopedSystem)>();
        query
            .iter(world)
            .filter(|(_, system)| system.schedule == schedule)
            .map(|(entity, _)| entity)
            .collect()
    };

    for entity in entities {
        if world.get_entity(entity).is_err() {
            continue;
        }
        world
            .run_system_with(SystemId::<(), ()>::from_entity(entity), ())
            .unwrap_or_else(|error| panic!("failed to run scoped system: {error:?}"));
    }
}

fn assert_scoped_system_driver(world: &World, schedule: InternedScheduleLabel) {
    let installed = world
        .get_resource::<ScopedSystemDrivers>()
        .is_some_and(|drivers| drivers.0.contains(&schedule));
    assert!(
        installed,
        "no scoped system driver is installed for schedule {schedule:?}; enable the matching \
         `schedule-*` feature or call `add_scoped_system_driver`"
    );
}

/// A plugin that installs the standard scoped system schedule drivers enabled
/// by this crate's features.
pub struct ComposePlugin;

impl Plugin for ComposePlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ScopedSystemDrivers>();
        source::configure(app);

        #[cfg(feature = "schedule-first")]
        add_scoped_system_driver(app, bevy_app::First);
        #[cfg(feature = "schedule-pre-update")]
        add_scoped_system_driver(app, bevy_app::PreUpdate);
        #[cfg(feature = "schedule-update")]
        add_scoped_system_driver(app, bevy_app::Update);
        #[cfg(feature = "schedule-post-update")]
        add_scoped_system_driver(app, bevy_app::PostUpdate);
        #[cfg(feature = "schedule-last")]
        add_scoped_system_driver(app, bevy_app::Last);
    }
}

/// Collects declarations while a recipe runs.
///
/// Signals and memos are materialized before the scene is applied, while
/// effects, systems, and observers are materialized after it. Systems and
/// observers wait until the whole view tree is mounted, so they cannot observe
/// or run during view construction. Nothing is spawned until the view is
/// actually spawned, so every spawn gets its own independent state.
#[derive(Default)]
pub struct ComposeBuilder {
    state: Vec<Declaration>,
    effects: Vec<Declaration>,
    systems: Vec<Declaration>,
    operations: Vec<Declaration>,
    observers: Vec<Declaration>,
    mounts: Vec<Declaration>,
    cleanups: Vec<Declaration>,
}

impl ComposeBuilder {
    pub(crate) fn push_state_declaration(
        &mut self,
        declaration: impl FnOnce(&mut World, Entity) + Send + 'static,
    ) {
        self.state.push(Box::new(declaration));
    }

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

    pub fn async_memo<T, E, F, Fut>(&mut self, function: F) -> AsyncHandle<T, E>
    where
        T: SignalValue,
        E: SignalValue,
        F: FnMut(EffectContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T, E>> + Send + 'static,
    {
        let handle = AsyncHandle::new();
        let spawned = handle.clone();
        self.state.push(Box::new(move |world, owner| {
            world.spawn_async_memo(function, &spawned, owner);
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

    /// Declares a system that runs at the scoped system driver installed for
    /// `schedule`.
    pub fn system<L, M, S>(&mut self, schedule: L, system: S)
    where
        L: ScheduleLabel,
        S: IntoSystem<(), (), M> + Send + 'static,
    {
        let schedule = schedule.intern();
        self.systems.push(Box::new(move |world, owner| {
            assert_scoped_system_driver(world, schedule);

            let id = world.register_system(system);
            let entity = id.entity();
            world
                .entity_mut(entity)
                .insert((ScopedSystem { schedule }, ScopeMemberOf(owner)));
        }));
    }

    /// Declares an operation handler and returns its send handle.
    ///
    /// The handler runs once for every request sent through
    /// [`Operations::send`], with the request as its `In<T>` input.
    pub fn operation<T, M, S>(&mut self, handler: S) -> Operation<T>
    where
        T: Send + Sync + 'static,
        S: IntoSystem<In<T>, (), M> + Send + 'static,
    {
        let handle = Operation::new();
        let bound = handle.clone();
        self.operations.push(Box::new(move |world, owner| {
            let id = world.register_system(handler);
            let entity = id.entity();
            world.entity_mut(entity).insert(ScopeMemberOf(owner));
            bound.bind(entity);
        }));
        handle
    }

    /// Declares a callback that runs once the view tree has been mounted.
    ///
    /// The callback receives the world and the view owner entity, so it can
    /// access resources and insert components. For example, use
    /// `world.resource_scope::<MyResource, _>(...)` to register a handle.
    pub fn on_mount<F>(&mut self, function: F)
    where
        F: FnOnce(&mut World, Entity) + Send + 'static,
    {
        self.mounts.push(Box::new(function));
    }

    /// Declares a callback that runs when the view owner is despawned.
    ///
    /// Cleanup callbacks run in reverse declaration order.
    pub fn on_cleanup<F>(&mut self, function: F)
    where
        F: FnOnce(&mut World, Entity) + Send + 'static,
    {
        self.cleanups.push(Box::new(function));
    }

    /// Declares a global observer owned by the view.
    pub fn observer<M, S>(&mut self, observer: S)
    where
        S: IntoObserver<M> + 'static,
    {
        self.observers.push(Box::new(move |world, owner| {
            let id = world.add_observer(observer).id();
            world.entity_mut(id).insert(ScopeMemberOf(owner));
        }));
    }

    /// Declares an observer that watches entity events targeting `target`.
    ///
    /// The target is resolved when behaviors are materialized, after the scene
    /// has bound node handles.
    pub fn observer_on<M, S>(&mut self, target: EntityHandle, observer: S)
    where
        S: IntoEntityObserver<M> + 'static,
    {
        self.observers.push(Box::new(move |world, owner| {
            let target = target.get_entity();
            if world.get_entity(target).is_err() {
                panic!("observer target entity {target:?} is not alive");
            }

            let entity = world.spawn(observer.into_observer_for_entity(target)).id();
            world.entity_mut(entity).insert(ScopeMemberOf(owner));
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

    /// Spawns the declared systems, operations, observers, mount hooks, and
    /// cleanup hooks after the scene and its child views have been mounted.
    pub fn materialize_behaviors(&mut self, world: &mut World, owner: Entity) {
        for declaration in self.systems.drain(..) {
            declaration(world, owner);
        }
        for declaration in self.operations.drain(..) {
            declaration(world, owner);
        }
        for declaration in self.cleanups.drain(..) {
            let cleanup: Cleanup = Box::new(move |world| declaration(world, owner));
            add_scope_cleanup(world, owner, cleanup);
        }
        for declaration in self.mounts.drain(..) {
            declaration(world, owner);
        }
        for declaration in self.observers.drain(..) {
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

pub(crate) fn with_current_builder<R>(function: impl FnOnce(&mut ComposeBuilder) -> R) -> R {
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

/// Declares an async memo.
///
/// The closure reads reactive dependencies synchronously and returns a future.
/// The future must only own data captured before it is returned.
/// Must be called while a declaration context is active.
pub fn async_memo<T, E, F, Fut>(function: F) -> AsyncHandle<T, E>
where
    T: SignalValue,
    E: SignalValue,
    F: FnMut(EffectContext) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<T, E>> + Send + 'static,
{
    with_current_builder(|builder| builder.async_memo(function))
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

/// Declares a system for the scoped system driver installed for `schedule`.
///
/// Must be called while a declaration context is active.
pub fn system<L, M, S>(schedule: L, system: S)
where
    L: ScheduleLabel,
    S: IntoSystem<(), (), M> + Send + 'static,
{
    with_current_builder(|builder| builder.system(schedule, system));
}

/// Declares an operation handler and returns its send handle.
///
/// The handler runs once for every request sent through [`Operations::send`].
/// Must be called while a declaration context is active.
pub fn operation<T, M, S>(handler: S) -> Operation<T>
where
    T: Send + Sync + 'static,
    S: IntoSystem<In<T>, (), M> + Send + 'static,
{
    with_current_builder(|builder| builder.operation(handler))
}

/// Declares a callback that runs once the view tree has been mounted.
///
/// The callback receives the world and the view owner entity.
/// Must be called while a declaration context is active.
pub fn on_mount<F>(function: F)
where
    F: FnOnce(&mut World, Entity) + Send + 'static,
{
    with_current_builder(|builder| builder.on_mount(function));
}

/// Declares a callback that runs when the view owner is despawned.
///
/// Must be called while a declaration context is active.
pub fn on_cleanup<F>(function: F)
where
    F: FnOnce(&mut World, Entity) + Send + 'static,
{
    with_current_builder(|builder| builder.on_cleanup(function));
}

/// Declares a global observer owned by the current view.
///
/// Must be called while a declaration context is active.
pub fn observer<M, S>(observer: S)
where
    S: IntoObserver<M> + 'static,
{
    with_current_builder(|builder| builder.observer(observer));
}

/// Declares an observer for entity events targeting `target`.
///
/// Must be called while a declaration context is active.
pub fn observer_on<M, S>(target: EntityHandle, observer: S)
where
    S: IntoEntityObserver<M> + 'static,
{
    with_current_builder(|builder| builder.observer_on(target, observer));
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        task::{Context, Poll, Waker},
    };

    use bevy_app::App;
    use bevy_ecs::system::RunSystemOnce;
    use leimi_reactivity::{
        AsyncFuture, AsyncHandle, AsyncRuntime, AsyncSpawner, AsyncStatus, AsyncTaskHandle,
        ReactivityPlugin, SignalQuery, WorldReactivityExt, refresh,
    };

    use super::*;

    struct ImmediateSpawner;

    struct ImmediateHandle;

    impl AsyncTaskHandle for ImmediateHandle {}

    impl AsyncSpawner for ImmediateSpawner {
        fn spawn(&self, mut future: AsyncFuture) -> Box<dyn AsyncTaskHandle> {
            let waker = Waker::noop();
            let mut context = Context::from_waker(waker);
            match future.as_mut().poll(&mut context) {
                Poll::Ready(()) => {}
                Poll::Pending => panic!("immediate spawner only supports ready futures"),
            }
            Box::new(ImmediateHandle)
        }
    }

    #[test]
    fn async_memo_declaration_binds_value_and_status_handles() {
        let mut app = App::new();
        app.add_plugins(ReactivityPlugin);
        app.insert_resource(AsyncRuntime::with_spawner(ImmediateSpawner));
        let runs = Arc::new(AtomicUsize::new(0));
        let task_runs = runs.clone();

        let (handle, mut builder) = {
            let guard = enter();
            let handle: AsyncHandle<u32, &'static str> = async_memo(move |_ctx| {
                task_runs.fetch_add(1, Ordering::SeqCst);
                async { Ok::<u32, &'static str>(7) }
            });
            let builder = take();
            drop(guard);
            (handle, builder)
        };

        let value = handle.value();
        let status = handle.status();
        let owner = app.world_mut().spawn_owner().id();
        builder.materialize_state(app.world_mut(), owner);

        app.update();
        app.update();

        assert_eq!(value.peek(app.world()), Some(&7));
        assert!(matches!(
            status.peek(app.world()).unwrap(),
            AsyncStatus::Ready
        ));
        assert_eq!(runs.load(Ordering::SeqCst), 1);

        let refresh_handle = handle.clone();
        app.world_mut()
            .run_system_once(move |mut signals: SignalQuery| {
                refresh(&refresh_handle, &mut signals);
            })
            .unwrap();

        app.update();
        assert_eq!(runs.load(Ordering::SeqCst), 2);
        assert!(matches!(
            status.peek(app.world()).unwrap(),
            AsyncStatus::Pending { has_value: true }
        ));

        app.update();
        assert!(matches!(
            status.peek(app.world()).unwrap(),
            AsyncStatus::Ready
        ));
    }
}
