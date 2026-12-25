use std::{
    future::poll_fn,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll, Waker},
};

use bevy_app::{App, TaskPoolPlugin};
use bevy_asset::AssetPlugin;
use bevy_ecs::{
    component::Component, entity::Entity, hierarchy::Children, system::RunSystemOnce, world::World,
};
use bevy_scene::{ScenePlugin, bsn};
use leimi_reactivity::{
    AsyncFuture, AsyncRuntime, AsyncSpawner, AsyncStatus, AsyncTaskHandle, ReactivityPlugin,
    ReadSignalHandle, SignalHandle,
};
use leimi_view::{
    Operation, Operations, View, ViewInstance, ViewPlugin, async_memo, bind, errored, loading,
    memo, signal, view,
};

#[derive(Component, Default, Clone, Debug, PartialEq)]
struct Label(String);

#[derive(Default)]
struct ManualState {
    next: u64,
    futures: std::collections::BTreeMap<u64, AsyncFuture>,
}

#[derive(Clone, Default)]
struct ManualSpawner(Arc<Mutex<ManualState>>);

impl ManualSpawner {
    fn pending(&self) -> usize {
        self.0.lock().unwrap().futures.len()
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
        self.state.lock().unwrap().futures.remove(&self.id);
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

fn setup_app() -> (App, ManualSpawner) {
    let spawner = ManualSpawner::default();
    let mut app = App::new();
    app.add_plugins((
        TaskPoolPlugin::default(),
        AssetPlugin::default(),
        ScenePlugin,
        ReactivityPlugin,
        ViewPlugin,
    ));
    app.insert_resource(AsyncRuntime::with_spawner(spawner.clone()));
    (app, spawner)
}

fn settle(app: &mut App) {
    app.update();
    app.update();
}

fn labels(world: &mut World) -> Vec<String> {
    let mut query = world.query::<&Label>();
    let mut labels = query
        .iter(world)
        .map(|label| label.0.clone())
        .collect::<Vec<_>>();
    labels.sort();
    labels
}

fn label_entity(world: &mut World, text: &str) -> Option<Entity> {
    let mut query = world.query::<(Entity, &Label)>();
    query
        .iter(world)
        .find(|(_, label)| label.0 == text)
        .map(|(entity, _)| entity)
}

fn fallback_view() -> impl View {
    view! {
        bsn! {
            Label("fallback")
        }
    }
}

fn content_view(value: ReadSignalHandle<u32>) -> impl View {
    view! {
        let text = memo(move |ctx| format!("content:{}", value.get(&ctx)));

        bsn! {
            Label(bind(text))
        }
    }
}

fn multi_content_view(values: (ReadSignalHandle<u32>, ReadSignalHandle<u32>)) -> impl View {
    let (first, second) = values;
    view! {
        let text = memo(move |ctx| {
            format!("content:{},{}", first.get(&ctx), second.get(&ctx))
        });

        bsn! {
            Label(bind(text))
        }
    }
}

fn error_view(
    status: ReadSignalHandle<AsyncStatus<&'static str>>,
    _reset: Operation<()>,
) -> impl View {
    view! {
        let text = memo(move |ctx| match status.get(&ctx) {
            AsyncStatus::Failed { error, .. } => format!("error:{error}"),
            _ => "error:unknown".to_owned(),
        });

        bsn! {
            Label(bind(text))
        }
    }
}

fn loading_view(gate: Arc<AtomicBool>, handles: Arc<Mutex<Vec<SignalHandle<u32>>>>) -> impl View {
    view! {
        let input = signal(1u32);
        handles.lock().unwrap().push(input.clone());
        let task_gate = gate.clone();
        let value = async_memo(move |ctx| {
            let current = *input.get(&ctx);
            let gate = task_gate.clone();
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
        });

        bsn! {
            #root
            Children [
                >loading(value, fallback_view, content_view)
            ]
        }
    }
}

fn multi_loading_view(
    first_gate: Arc<AtomicBool>,
    second_gate: Arc<AtomicBool>,
    handles: Arc<Mutex<Vec<SignalHandle<u32>>>>,
) -> impl View {
    view! {
        let first_input = signal(1u32);
        let second_input = signal(3u32);
        {
            let mut handles = handles.lock().unwrap();
            handles.push(first_input.clone());
            handles.push(second_input.clone());
        }

        let first_task_gate = first_gate.clone();
        let first = async_memo(move |ctx| {
            let current = *first_input.get(&ctx);
            let gate = first_task_gate.clone();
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
        });

        let second_task_gate = second_gate.clone();
        let second = async_memo(move |ctx| {
            let current = *second_input.get(&ctx);
            let gate = second_task_gate.clone();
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
        });

        bsn! {
            #root
            Children [
                >loading(
                    (first, second),
                    fallback_view,
                    multi_content_view,
                )
            ]
        }
    }
}

fn error_handling_view(
    fail: Arc<AtomicBool>,
    handles: Arc<Mutex<Vec<SignalHandle<u32>>>>,
) -> impl View {
    view! {
        let input = signal(1u32);
        handles.lock().unwrap().push(input.clone());
        let task_fail = fail.clone();
        let value = async_memo(move |ctx| {
            let current = *input.get(&ctx);
            let fail = task_fail.clone();
            async move {
                if fail.load(Ordering::SeqCst) {
                    Err("boom")
                } else {
                    Ok(current * 2)
                }
            }
        });

        bsn! {
            #root
            Children [
                >errored(
                    value,
                    error_view,
                    |value| loading(value, fallback_view, content_view),
                )
            ]
        }
    }
}

fn reset_handling_view(
    fail: Arc<AtomicBool>,
    handles: Arc<Mutex<Vec<SignalHandle<u32>>>>,
    reset_slot: Arc<Mutex<Option<Operation<()>>>>,
) -> impl View {
    view! {
        let input = signal(1u32);
        handles.lock().unwrap().push(input.clone());
        let task_fail = fail.clone();
        let value = async_memo(move |ctx| {
            let current = *input.get(&ctx);
            let fail = task_fail.clone();
            async move {
                if fail.load(Ordering::SeqCst) {
                    Err("boom")
                } else {
                    Ok(current * 2)
                }
            }
        });

        bsn! {
            #root
            Children [
                >errored(
                    value,
                    |status, reset| {
                        reset_slot.lock().unwrap().replace(reset.clone());
                        error_view(status, reset)
                    },
                    |value| loading(value, fallback_view, content_view),
                )
            ]
        }
    }
}

fn spawn_view(app: &mut App, view: impl View) -> Entity {
    let instance: ViewInstance = app.world_mut().run_system_once(view.spawn()).unwrap();
    instance.owner()
}

#[test]
fn loading_mounts_content_after_ready_and_keeps_it_during_refresh() {
    let (mut app, spawner) = setup_app();
    let gate = Arc::new(AtomicBool::new(false));
    let handles = Arc::new(Mutex::new(Vec::new()));
    let owner = spawn_view(&mut app, loading_view(gate.clone(), handles.clone()));

    settle(&mut app);
    assert_eq!(labels(app.world_mut()), ["fallback"]);
    assert_eq!(spawner.pending(), 1);

    gate.store(true, Ordering::SeqCst);
    spawner.run_ready();
    settle(&mut app);

    assert_eq!(labels(app.world_mut()), ["content:2"]);
    let content_entity = label_entity(app.world_mut(), "content:2").unwrap();

    let input = handles.lock().unwrap()[0].clone();
    assert!(input.try_set_world(app.world_mut(), |value| *value = 5));
    settle(&mut app);

    assert_eq!(labels(app.world_mut()), ["content:2"]);
    assert_eq!(
        label_entity(app.world_mut(), "content:2"),
        Some(content_entity)
    );
    assert_eq!(spawner.pending(), 1);

    spawner.run_ready();
    settle(&mut app);

    assert_eq!(labels(app.world_mut()), ["content:10"]);
    assert_eq!(
        label_entity(app.world_mut(), "content:10"),
        Some(content_entity)
    );

    app.world_mut().entity_mut(owner).despawn();
    settle(&mut app);
    assert!(labels(app.world_mut()).is_empty());
}

#[test]
fn loading_waits_for_every_source() {
    let (mut app, spawner) = setup_app();
    let first_gate = Arc::new(AtomicBool::new(false));
    let second_gate = Arc::new(AtomicBool::new(false));
    let handles = Arc::new(Mutex::new(Vec::new()));
    let owner = spawn_view(
        &mut app,
        multi_loading_view(first_gate.clone(), second_gate.clone(), handles.clone()),
    );

    settle(&mut app);
    assert_eq!(labels(app.world_mut()), ["fallback"]);
    assert_eq!(spawner.pending(), 2);

    first_gate.store(true, Ordering::SeqCst);
    spawner.run_ready();
    settle(&mut app);
    assert_eq!(labels(app.world_mut()), ["fallback"]);
    assert_eq!(spawner.pending(), 1);

    second_gate.store(true, Ordering::SeqCst);
    spawner.run_ready();
    settle(&mut app);
    assert_eq!(labels(app.world_mut()), ["content:2,6"]);

    let content_entity = label_entity(app.world_mut(), "content:2,6").unwrap();
    let first_input = handles.lock().unwrap()[0].clone();
    assert!(first_input.try_set_world(app.world_mut(), |value| *value = 4));
    settle(&mut app);

    assert_eq!(labels(app.world_mut()), ["content:2,6"]);
    assert_eq!(
        label_entity(app.world_mut(), "content:2,6"),
        Some(content_entity)
    );

    spawner.run_ready();
    settle(&mut app);
    assert_eq!(labels(app.world_mut()), ["content:8,6"]);
    assert_eq!(
        label_entity(app.world_mut(), "content:8,6"),
        Some(content_entity)
    );

    app.world_mut().entity_mut(owner).despawn();
    settle(&mut app);
    assert!(labels(app.world_mut()).is_empty());
}

#[test]
fn errored_replaces_content_and_recovers_after_error_clears() {
    let (mut app, spawner) = setup_app();
    let fail = Arc::new(AtomicBool::new(false));
    let handles = Arc::new(Mutex::new(Vec::new()));
    let owner = spawn_view(&mut app, error_handling_view(fail.clone(), handles.clone()));

    settle(&mut app);
    assert_eq!(labels(app.world_mut()), ["fallback"]);

    spawner.run_ready();
    settle(&mut app);
    assert_eq!(labels(app.world_mut()), ["content:2"]);

    let input = handles.lock().unwrap()[0].clone();
    fail.store(true, Ordering::SeqCst);
    assert!(input.try_set_world(app.world_mut(), |value| *value = 4));
    settle(&mut app);
    assert_eq!(labels(app.world_mut()), ["content:2"]);

    spawner.run_ready();
    settle(&mut app);
    assert_eq!(labels(app.world_mut()), ["error:boom"]);

    fail.store(false, Ordering::SeqCst);
    assert!(input.try_set_world(app.world_mut(), |value| *value = 5));
    settle(&mut app);
    // The errored boundary remounts the loading boundary, which in turn starts
    // with its own fallback before mounting content.
    settle(&mut app);
    assert_eq!(labels(app.world_mut()), ["content:2"]);

    spawner.run_ready();
    settle(&mut app);
    settle(&mut app);
    assert_eq!(labels(app.world_mut()), ["content:10"]);

    app.world_mut().entity_mut(owner).despawn();
    settle(&mut app);
    assert!(labels(app.world_mut()).is_empty());
}

#[test]
fn errored_reset_retries_failed_sources_with_the_same_inputs() {
    let (mut app, spawner) = setup_app();
    let fail = Arc::new(AtomicBool::new(false));
    let handles = Arc::new(Mutex::new(Vec::new()));
    let reset_slot = Arc::new(Mutex::new(None));
    let owner = spawn_view(
        &mut app,
        reset_handling_view(fail.clone(), handles.clone(), reset_slot.clone()),
    );

    settle(&mut app);
    spawner.run_ready();
    settle(&mut app);
    assert_eq!(labels(app.world_mut()), ["content:2"]);

    let input = handles.lock().unwrap()[0].clone();
    fail.store(true, Ordering::SeqCst);
    assert!(input.try_set_world(app.world_mut(), |value| *value = 4));
    settle(&mut app);
    spawner.run_ready();
    settle(&mut app);
    assert_eq!(labels(app.world_mut()), ["error:boom"]);

    let reset = reset_slot
        .lock()
        .unwrap()
        .clone()
        .expect("the error fallback should receive a reset operation");
    fail.store(false, Ordering::SeqCst);
    app.world_mut()
        .run_system_once(move |mut operations: Operations| {
            operations.send(&reset, ());
        })
        .unwrap();

    app.update();
    assert_eq!(spawner.pending(), 1);
    spawner.run_ready();
    settle(&mut app);

    assert_eq!(labels(app.world_mut()), ["content:8"]);

    app.world_mut().entity_mut(owner).despawn();
    settle(&mut app);
    assert!(labels(app.world_mut()).is_empty());
}
