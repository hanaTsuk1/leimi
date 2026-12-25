use std::{
    future::Future,
    marker::PhantomData,
    pin::Pin,
    sync::{
        Mutex,
        mpsc::{self, Receiver, Sender},
    },
};

use bevy_ecs::{component::Component, entity::Entity, resource::Resource, world::World};

use crate::{
    EffectContext, ReadSignalHandle, Signal, SignalHandle, SignalQuery, SignalValue,
    WorldReactivityExt,
};

/// A future spawned by the async memo runtime.
pub type AsyncFuture = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;

/// Spawns the futures used by [`AsyncRuntime`].
pub trait AsyncSpawner: Send + Sync + 'static {
    /// Starts `future` and returns a handle that cancels it when dropped.
    fn spawn(&self, future: AsyncFuture) -> Box<dyn AsyncTaskHandle>;
}

/// A handle to a spawned async task.
///
/// Dropping the handle cancels the task when the spawner supports
/// cancellation. Completion results are checked against their generation, so
/// an already delivered result from a cancelled task is still ignored.
pub trait AsyncTaskHandle: Send + Sync + 'static {}

struct BevyAsyncSpawner;

impl AsyncSpawner for BevyAsyncSpawner {
    fn spawn(&self, future: AsyncFuture) -> Box<dyn AsyncTaskHandle> {
        Box::new(BevyTaskHandle {
            _task: bevy_tasks::IoTaskPool::get().spawn(future),
        })
    }
}

struct BevyTaskHandle {
    _task: bevy_tasks::Task<()>,
}

impl AsyncTaskHandle for BevyTaskHandle {}

struct AsyncCompletion {
    memo: Entity,
    generation: u64,
    apply: Box<dyn FnOnce(&mut World) + Send + 'static>,
}

/// Runtime support for [`WorldReactivityExt::spawn_async_memo`].
///
/// By default futures are spawned onto Bevy's [`IoTaskPool`](bevy_tasks::IoTaskPool).
/// Replace this resource with [`AsyncRuntime::with_spawner`] to use another
/// executor.
#[derive(Resource)]
pub struct AsyncRuntime {
    sender: Sender<AsyncCompletion>,
    receiver: Mutex<Receiver<AsyncCompletion>>,
    spawner: Box<dyn AsyncSpawner>,
}

impl AsyncRuntime {
    /// Creates a runtime that spawns futures with `spawner`.
    pub fn with_spawner(spawner: impl AsyncSpawner) -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            sender,
            receiver: Mutex::new(receiver),
            spawner: Box::new(spawner),
        }
    }

    fn sender(&self) -> Sender<AsyncCompletion> {
        self.sender.clone()
    }

    fn spawn(&self, future: AsyncFuture) -> Box<dyn AsyncTaskHandle> {
        self.spawner.spawn(future)
    }
}

impl Default for AsyncRuntime {
    fn default() -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            sender,
            receiver: Mutex::new(receiver),
            spawner: Box::new(BevyAsyncSpawner),
        }
    }
}

/// The loading state of an async memo.
pub enum AsyncStatus<E> {
    /// The async memo is loading.
    ///
    /// `has_value` is true when a previous successful value is still available.
    Pending {
        /// Whether the value signal has already been produced at least once.
        has_value: bool,
    },
    /// The last request completed successfully.
    Ready,
    /// The last request failed.
    Failed {
        /// Whether a previous successful value is still available.
        has_value: bool,
        /// The error returned by the future.
        error: E,
    },
}

impl<E> AsyncStatus<E> {
    /// Returns whether a successful value has been produced at least once.
    pub fn has_value(&self) -> bool {
        match self {
            Self::Pending { has_value } | Self::Failed { has_value, .. } => *has_value,
            Self::Ready => true,
        }
    }

    /// Returns whether the last request is still pending.
    pub fn is_pending(&self) -> bool {
        matches!(self, Self::Pending { .. })
    }

    /// Returns whether the last request failed.
    pub fn is_failed(&self) -> bool {
        matches!(self, Self::Failed { .. })
    }

    /// Returns the error of the last request, if it failed.
    pub fn error(&self) -> Option<&E> {
        match self {
            Self::Failed { error, .. } => Some(error),
            _ => None,
        }
    }
}

/// A cloneable handle to an async memo's value and status.
pub struct AsyncHandle<T, E> {
    value: ReadSignalHandle<T>,
    status: ReadSignalHandle<AsyncStatus<E>>,
    refresh: SignalHandle<u64>,
}

impl<T, E> AsyncHandle<T, E> {
    /// Creates an unbound handle pair.
    pub fn new() -> Self {
        Self {
            value: ReadSignalHandle::new(),
            status: ReadSignalHandle::new(),
            refresh: SignalHandle::new(),
        }
    }

    /// Returns the value handle.
    ///
    /// The handle becomes valid after the first successful completion. Use
    /// [`status`](Self::status) to wait for [`AsyncStatus::has_value`].
    pub fn value(&self) -> ReadSignalHandle<T> {
        self.value.clone()
    }

    /// Returns the status handle.
    pub fn status(&self) -> ReadSignalHandle<AsyncStatus<E>> {
        self.status.clone()
    }

    /// Returns the signal that forces the async memo to run again.
    ///
    /// Prefer [`refresh`] for imperative refreshes. This handle is exposed for
    /// custom actions that need to bump the revision directly.
    pub fn refresh_handle(&self) -> SignalHandle<u64> {
        self.refresh.clone()
    }
}

impl<T, E> Clone for AsyncHandle<T, E> {
    fn clone(&self) -> Self {
        Self {
            value: self.value.clone(),
            status: self.status.clone(),
            refresh: self.refresh.clone(),
        }
    }
}

impl<T, E> Default for AsyncHandle<T, E> {
    fn default() -> Self {
        Self::new()
    }
}

/// Forces an async memo to run again without changing its inputs.
///
/// The previous value is kept while the new request is pending.
pub fn refresh<T, E>(handle: &AsyncHandle<T, E>, signals: &mut SignalQuery) {
    signals.set(&handle.refresh, |revision| {
        *revision = revision.wrapping_add(1)
    });
}

trait AsyncMemoRunner: Send + Sync {
    fn start(
        &mut self,
        ctx: EffectContext,
        runtime: &AsyncRuntime,
        memo: Entity,
        generation: u64,
    ) -> Box<dyn AsyncTaskHandle>;

    fn mark_pending(&self, status: &mut Signal);
}

struct FunctionAsyncMemo<F, Fut, T, E> {
    function: F,
    value: ReadSignalHandle<T>,
    refresh: SignalHandle<u64>,
    owner: Entity,
    marker: PhantomData<fn() -> (Fut, E)>,
}

impl<F, Fut, T, E> AsyncMemoRunner for FunctionAsyncMemo<F, Fut, T, E>
where
    F: FnMut(EffectContext) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<T, E>> + Send + 'static,
    T: SignalValue,
    E: SignalValue,
{
    fn start(
        &mut self,
        ctx: EffectContext,
        runtime: &AsyncRuntime,
        memo: Entity,
        generation: u64,
    ) -> Box<dyn AsyncTaskHandle> {
        let _ = ctx.get::<u64>(self.refresh.get_entity());
        let future = (self.function)(ctx);
        let value = self.value.clone();
        let owner = self.owner;
        let sender = runtime.sender();

        let future = async move {
            let result = future.await;
            let apply: Box<dyn FnOnce(&mut World) + Send + 'static> = Box::new(move |world| {
                commit_async_result::<T, E>(world, memo, owner, &value, result);
            });
            let _ = sender.send(AsyncCompletion {
                memo,
                generation,
                apply,
            });
        };

        runtime.spawn(Box::pin(future))
    }

    fn mark_pending(&self, status: &mut Signal) {
        let has_value = self.value.try_get_entity().is_some();
        if let Some(status) = status.try_get_mut::<AsyncStatus<E>>() {
            let update = match status {
                AsyncStatus::Pending { has_value: current } => *current != has_value,
                _ => true,
            };
            if update {
                *status = AsyncStatus::Pending { has_value };
            }
        }
    }
}

#[derive(Component)]
#[component(on_despawn = crate::on_despawn_memo)]
pub(crate) struct AsyncMemo {
    runner: Box<dyn AsyncMemoRunner>,
    task: Option<Box<dyn AsyncTaskHandle>>,
    generation: u64,
}

impl AsyncMemo {
    pub(crate) fn new<T, E, F, Fut>(
        function: F,
        value: ReadSignalHandle<T>,
        refresh: SignalHandle<u64>,
        owner: Entity,
    ) -> Self
    where
        F: FnMut(EffectContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T, E>> + Send + 'static,
        T: SignalValue,
        E: SignalValue,
    {
        Self {
            runner: Box::new(FunctionAsyncMemo::<F, Fut, T, E> {
                function,
                value,
                refresh,
                owner,
                marker: PhantomData,
            }),
            task: None,
            generation: 0,
        }
    }

    /// Replaces the previous dependency set with an empty one, using the same
    /// rule as normal memos. The closure's signal reads add their entries.
    pub(crate) fn begin_rerun(&mut self, status: &mut Signal) {
        self.task = None;
        self.generation = self.generation.wrapping_add(1);
        self.runner.mark_pending(status);
    }

    pub(crate) fn start(&mut self, ctx: EffectContext, runtime: &AsyncRuntime, memo: Entity) {
        self.task = Some(self.runner.start(ctx, runtime, memo, self.generation));
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }
}

fn commit_async_result<T: SignalValue, E: SignalValue>(
    world: &mut World,
    memo: Entity,
    owner: Entity,
    value: &ReadSignalHandle<T>,
    result: Result<T, E>,
) {
    if world.get_entity(memo).is_err() || world.get_entity(owner).is_err() {
        return;
    }

    match result {
        Ok(next) => {
            if let Some(entity) = value.try_get_entity() {
                let mut signal = world
                    .get_mut::<Signal>(entity)
                    .expect("async memo value signal disappeared");
                *signal.get_mut::<T>() = next;
            } else {
                let entity = world.spawn_signal(next, owner).id();
                value.bind(entity);
            }

            let mut status = world
                .get_mut::<Signal>(memo)
                .expect("async memo status signal disappeared");
            *status.get_mut::<AsyncStatus<E>>() = AsyncStatus::Ready;
        }
        Err(error) => {
            let has_value = value.try_get_entity().is_some();
            let mut status = world
                .get_mut::<Signal>(memo)
                .expect("async memo status signal disappeared");
            *status.get_mut::<AsyncStatus<E>>() = AsyncStatus::Failed { has_value, error };
        }
    }
}

pub(crate) fn apply_async_completions(world: &mut World) {
    let completions = {
        let runtime = world.resource::<AsyncRuntime>();
        let receiver = runtime
            .receiver
            .lock()
            .expect("async completion receiver is poisoned");
        receiver.try_iter().collect::<Vec<_>>()
    };

    for completion in completions {
        let current = world
            .get::<AsyncMemo>(completion.memo)
            .is_some_and(|memo| memo.generation() == completion.generation);
        if current {
            (completion.apply)(world);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeMap,
        future::poll_fn,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
        task::{Context, Poll, Waker},
    };

    use bevy_app::App;
    use bevy_ecs::entity::Entity;

    use super::*;
    use crate::{ReactivityPlugin, ReadSignalHandle, Signal, WorldReactivityExt};

    #[derive(Default)]
    struct ManualState {
        next: u64,
        futures: BTreeMap<u64, AsyncFuture>,
        canceled: usize,
    }

    #[derive(Clone, Default)]
    struct ManualSpawner(Arc<Mutex<ManualState>>);

    impl ManualSpawner {
        fn pending(&self) -> usize {
            self.0.lock().unwrap().futures.len()
        }

        fn canceled(&self) -> usize {
            self.0.lock().unwrap().canceled
        }

        fn run_ready(&self) {
            let mut state = self.0.lock().unwrap();
            let waker = Waker::noop();
            let mut context = Context::from_waker(waker);
            let ids = state.futures.keys().copied().collect::<Vec<_>>();
            let mut ready = Vec::new();
            for id in ids {
                if let Some(future) = state.futures.get_mut(&id)
                    && future.as_mut().poll(&mut context).is_ready()
                {
                    ready.push(id);
                }
            }
            for id in ready {
                state.futures.remove(&id);
            }
        }
    }

    struct ManualHandle {
        state: Arc<Mutex<ManualState>>,
        id: u64,
    }

    impl AsyncTaskHandle for ManualHandle {}

    impl Drop for ManualHandle {
        fn drop(&mut self) {
            let mut state = self.state.lock().unwrap();
            if state.futures.remove(&self.id).is_some() {
                state.canceled += 1;
            }
        }
    }

    impl AsyncSpawner for ManualSpawner {
        fn spawn(&self, future: AsyncFuture) -> Box<dyn AsyncTaskHandle> {
            let mut state = self.0.lock().unwrap();
            let id = state.next;
            state.next += 1;
            state.futures.insert(id, future);
            Box::new(ManualHandle {
                state: self.0.clone(),
                id,
            })
        }
    }

    fn app_with_spawner() -> (App, ManualSpawner) {
        let spawner = ManualSpawner::default();
        let mut app = App::new();
        app.add_plugins(ReactivityPlugin);
        app.insert_resource(AsyncRuntime::with_spawner(spawner.clone()));
        (app, spawner)
    }

    fn set_signal<T: 'static>(app: &mut App, entity: Entity, value: T) {
        let mut signal = app.world_mut().get_mut::<Signal>(entity).unwrap();
        *signal.get_mut::<T>() = value;
    }

    #[test]
    fn async_memo_keeps_previous_value_while_refreshing() {
        let (mut app, spawner) = app_with_spawner();
        let runs = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(AtomicBool::new(false));

        let (input, value, status) = {
            let world = app.world_mut();
            let owner = world.spawn_owner().id();
            let input = world.spawn_signal(2u32, owner).id();
            let value = ReadSignalHandle::<u32>::new();
            let status = ReadSignalHandle::<AsyncStatus<&'static str>>::new();
            let refresh = SignalHandle::<u64>::new();
            let input_handle = ReadSignalHandle::<u32>::from_entity(input);
            let runs = runs.clone();
            let gate = gate.clone();
            let memo = world
                .spawn_async_memo(
                    move |ctx| {
                        let current = *input_handle.get(&ctx);
                        runs.fetch_add(1, Ordering::SeqCst);
                        let gate = gate.clone();
                        async move {
                            poll_fn(|_| {
                                if gate.load(Ordering::SeqCst) {
                                    Poll::Ready(())
                                } else {
                                    Poll::Pending
                                }
                            })
                            .await;
                            Ok::<u32, &'static str>(current * 2)
                        }
                    },
                    value.clone(),
                    refresh,
                    owner,
                )
                .id();
            status.bind(memo);
            (input, value, status)
        };

        app.update();
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert_eq!(spawner.pending(), 1);
        assert!(value.try_get_entity().is_none());
        assert!(matches!(
            status.peek(app.world()).unwrap(),
            AsyncStatus::Pending { has_value: false }
        ));

        gate.store(true, Ordering::SeqCst);
        spawner.run_ready();
        app.update();

        assert_eq!(value.peek(app.world()), Some(&4));
        assert!(value.try_get_entity().is_some());
        assert!(matches!(
            status.peek(app.world()).unwrap(),
            AsyncStatus::Ready
        ));

        set_signal(&mut app, input, 5u32);
        app.update();

        assert_eq!(runs.load(Ordering::SeqCst), 2);
        assert_eq!(value.peek(app.world()), Some(&4));
        assert!(matches!(
            status.peek(app.world()).unwrap(),
            AsyncStatus::Pending { has_value: true }
        ));

        spawner.run_ready();
        app.update();

        assert_eq!(value.peek(app.world()), Some(&10));
        assert!(matches!(
            status.peek(app.world()).unwrap(),
            AsyncStatus::Ready
        ));
    }

    #[test]
    fn async_memo_without_dependencies_starts_once() {
        let (mut app, spawner) = app_with_spawner();
        let runs = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(AtomicBool::new(false));

        let (value, status) = {
            let world = app.world_mut();
            let owner = world.spawn_owner().id();
            let value = ReadSignalHandle::<u32>::new();
            let status = ReadSignalHandle::<AsyncStatus<()>>::new();
            let refresh = SignalHandle::<u64>::new();
            let runs = runs.clone();
            let gate = gate.clone();
            let memo = world
                .spawn_async_memo(
                    move |_ctx| {
                        runs.fetch_add(1, Ordering::SeqCst);
                        let gate = gate.clone();
                        async move {
                            poll_fn(|_| {
                                if gate.load(Ordering::SeqCst) {
                                    Poll::Ready(())
                                } else {
                                    Poll::Pending
                                }
                            })
                            .await;
                            Ok::<u32, ()>(1)
                        }
                    },
                    value.clone(),
                    refresh,
                    owner,
                )
                .id();
            status.bind(memo);
            (value, status)
        };

        app.update();
        app.update();
        app.update();

        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert_eq!(spawner.pending(), 1);

        gate.store(true, Ordering::SeqCst);
        spawner.run_ready();
        app.update();

        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert_eq!(value.peek(app.world()), Some(&1));
        assert!(matches!(
            status.peek(app.world()).unwrap(),
            AsyncStatus::Ready
        ));
    }

    #[test]
    fn async_memo_failure_keeps_previous_value() {
        let (mut app, spawner) = app_with_spawner();
        let runs = Arc::new(AtomicUsize::new(0));

        let (input, value, status) = {
            let world = app.world_mut();
            let owner = world.spawn_owner().id();
            let input = world.spawn_signal(1u32, owner).id();
            let value = ReadSignalHandle::<u32>::new();
            let status = ReadSignalHandle::<AsyncStatus<&'static str>>::new();
            let refresh = SignalHandle::<u64>::new();
            let input_handle = ReadSignalHandle::<u32>::from_entity(input);
            let runs = runs.clone();
            let memo = world
                .spawn_async_memo(
                    move |ctx| {
                        let current = *input_handle.get(&ctx);
                        let run = runs.fetch_add(1, Ordering::SeqCst);
                        async move { if run == 1 { Err("boom") } else { Ok(current) } }
                    },
                    value.clone(),
                    refresh,
                    owner,
                )
                .id();
            status.bind(memo);
            (input, value, status)
        };

        app.update();
        spawner.run_ready();
        app.update();
        assert_eq!(value.peek(app.world()), Some(&1));

        set_signal(&mut app, input, 2u32);
        app.update();
        spawner.run_ready();
        app.update();

        assert_eq!(value.peek(app.world()), Some(&1));
        match status.peek(app.world()).unwrap() {
            AsyncStatus::Failed { has_value, error } => {
                assert!(*has_value);
                assert_eq!(*error, "boom");
            }
            _ => panic!("expected a failed status"),
        }

        set_signal(&mut app, input, 3u32);
        app.update();
        spawner.run_ready();
        app.update();

        assert_eq!(value.peek(app.world()), Some(&3));
        assert!(matches!(
            status.peek(app.world()).unwrap(),
            AsyncStatus::Ready
        ));
    }

    #[test]
    fn changing_dependencies_or_despawn_cancels_in_flight_tasks() {
        let (mut app, spawner) = app_with_spawner();

        let (owner, input) = {
            let world = app.world_mut();
            let owner = world.spawn_owner().id();
            let input = world.spawn_signal(0u32, owner).id();
            let value = ReadSignalHandle::<u32>::new();
            let refresh = SignalHandle::<u64>::new();
            let input_handle = ReadSignalHandle::<u32>::from_entity(input);
            world.spawn_async_memo(
                move |ctx| {
                    let _ = *input_handle.get(&ctx);
                    std::future::pending::<Result<u32, ()>>()
                },
                value,
                refresh,
                owner,
            );
            (owner, input)
        };

        app.update();
        assert_eq!(spawner.pending(), 1);
        assert_eq!(spawner.canceled(), 0);

        set_signal(&mut app, input, 1u32);
        app.update();
        assert_eq!(spawner.pending(), 1);
        assert_eq!(spawner.canceled(), 1);

        app.world_mut().entity_mut(owner).despawn();
        app.update();
        assert_eq!(spawner.pending(), 0);
        assert_eq!(spawner.canceled(), 2);
    }
}
