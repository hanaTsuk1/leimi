use bevy_app::App;
use bevy_ecs::{
    change_detection::Tick, component::Component, entity::Entity, resource::Resource,
    schedule::IntoScheduleConfigs, system::Res, world::World,
};
use leimi_reactivity::{ApplyMemoSet, EntityHandle, ReactivitySchedule, ReadSignalHandle};

use crate::{on_cleanup, on_mount, signal};

type Poll = Box<dyn FnMut(&mut World, Tick, Tick) + Send + Sync>;

struct SourceEntry {
    id: Entity,
    poll: Poll,
}

/// World-scoped registry for `component_signal` / `resource_signal` sources.
#[derive(Resource, Default)]
struct EcsSignalSources {
    entries: Vec<SourceEntry>,
}

fn add_source(world: &mut World, id: Entity, poll: Poll) {
    let mut sources = world
        .get_resource_mut::<EcsSignalSources>()
        .expect("ECS signal sources require ComposePlugin");
    sources.entries.push(SourceEntry { id, poll });
}

fn remove_source(world: &mut World, id: Entity) {
    if let Some(mut sources) = world.get_resource_mut::<EcsSignalSources>() {
        sources.entries.retain(|source| source.id != id);
    }
}

fn has_sources(sources: Res<EcsSignalSources>) -> bool {
    !sources.entries.is_empty()
}

fn drive_sources(world: &mut World) {
    let last_run = world.last_change_tick();
    let this_run = world.read_change_tick();

    world.resource_scope::<EcsSignalSources, _>(|world, mut sources| {
        for source in &mut sources.entries {
            (source.poll)(world, last_run, this_run);
        }
    });
}

pub(crate) fn configure(app: &mut App) {
    app.init_resource::<EcsSignalSources>();
    app.add_systems(
        ReactivitySchedule,
        drive_sources.before(ApplyMemoSet).run_if(has_sources),
    );
}

/// Creates a read-only signal backed by a component on a single entity.
///
/// `select` receives `None` when the target entity is missing or the component
/// is absent. It is called only when the component's change tick advances or
/// its presence changes. The returned signal is initialized with
/// `select(None)` and is updated by a shared driver in the reactivity schedule.
///
/// Requires [`crate::ComposePlugin`]. The source is automatically removed when
/// the view owner is despawned.
pub fn component_signal<C, T, F>(target: EntityHandle, select: F) -> ReadSignalHandle<T>
where
    C: Component,
    T: PartialEq + Clone + Send + Sync + 'static,
    F: Fn(Option<&C>) -> T + Send + Sync + 'static,
{
    let initial = select(None);
    let handle = signal(initial.clone());
    let cleanup_handle = handle.clone();
    let source_handle = handle.clone();

    on_cleanup(move |world, _owner| {
        if let Some(entity) = cleanup_handle.try_get_entity() {
            remove_source(world, entity);
        }
    });

    on_mount(move |world, _owner| {
        let Some(id) = source_handle.try_get_entity() else {
            return;
        };

        let mut initialized = false;
        let mut present = false;
        let mut last = initial;
        let poll_handle = source_handle;

        let poll: Poll = Box::new(move |world, last_run, this_run| {
            let target_entity = target.try_get_entity();
            let ticks = target_entity.and_then(|target| {
                world
                    .get_entity(target)
                    .ok()
                    .and_then(|entity| entity.get_change_ticks::<C>())
            });
            let now_present = ticks.is_some();
            let changed = !initialized
                || now_present != present
                || ticks.is_some_and(|ticks| ticks.is_changed(last_run, this_run));
            if !changed {
                return;
            }

            let next = {
                let component = target_entity.and_then(|target| {
                    world
                        .get_entity(target)
                        .ok()
                        .and_then(|entity| entity.get::<C>())
                });
                select(component)
            };

            initialized = true;
            present = now_present;

            if next != last {
                let _ = poll_handle.try_set_world(world, |value| {
                    *value = next.clone();
                });
                last = next;
            }
        });

        add_source(world, id, poll);
    });

    handle.read()
}

/// Creates a read-only signal backed by a resource.
///
/// `select` receives `None` when the resource is absent. It is called only when
/// the resource's change tick advances or its presence changes. The returned
/// signal is initialized with `select(None)`.
///
/// Requires [`crate::ComposePlugin`]. The source is automatically removed when
/// the view owner is despawned.
pub fn resource_signal<R, T, F>(select: F) -> ReadSignalHandle<T>
where
    R: Resource,
    T: PartialEq + Clone + Send + Sync + 'static,
    F: Fn(Option<&R>) -> T + Send + Sync + 'static,
{
    let initial = select(None);
    let handle = signal(initial.clone());
    let cleanup_handle = handle.clone();
    let source_handle = handle.clone();

    on_cleanup(move |world, _owner| {
        if let Some(entity) = cleanup_handle.try_get_entity() {
            remove_source(world, entity);
        }
    });

    on_mount(move |world, _owner| {
        let Some(id) = source_handle.try_get_entity() else {
            return;
        };

        let mut initialized = false;
        let mut present = false;
        let mut last = initial;
        let poll_handle = source_handle;

        let poll: Poll = Box::new(move |world, last_run, this_run| {
            let ticks = world.get_resource_change_ticks::<R>();
            let now_present = ticks.is_some();
            let changed = !initialized
                || now_present != present
                || ticks.is_some_and(|ticks| ticks.is_changed(last_run, this_run));
            if !changed {
                return;
            }

            let next = {
                let resource = world.get_resource::<R>();
                select(resource)
            };

            initialized = true;
            present = now_present;

            if next != last {
                let _ = poll_handle.try_set_world(world, |value| {
                    *value = next.clone();
                });
                last = next;
            }
        });

        add_source(world, id, poll);
    });

    handle.read()
}
