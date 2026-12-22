use bevy_app::{App, TaskPoolPlugin};
use bevy_asset::AssetPlugin;
use bevy_ecs::{
    component::Component,
    entity::Entity,
    event::EntityEvent,
    observer::On,
    resource::Resource,
    system::{Res, ResMut, RunSystemOnce},
};
use bevy_scene::{ScenePlugin, bsn, on};
use leimi_reactivity::{
    ReactivityPlugin, ReadSignalQuery, Signal, SignalHandle, SignalQuery, WorldReactivityExt,
};
use leimi_view::{View, ViewInstance, ViewPlugin, view};

#[derive(Component, Default, Clone)]
struct Marker;

#[derive(EntityEvent)]
struct Bump {
    entity: Entity,
}

#[derive(Resource, Default)]
struct Seen(u32);

#[derive(Resource)]
struct Handles {
    source: SignalHandle<u32>,
    target: SignalHandle<u32>,
}

fn setup_app() -> App {
    let mut app = App::new();
    app.add_plugins((
        TaskPoolPlugin::default(),
        AssetPlugin::default(),
        ScenePlugin,
        ReactivityPlugin,
        ViewPlugin,
    ));
    app.init_resource::<Seen>();
    app
}

fn outer_query_view(source: SignalHandle<u32>, target: SignalHandle<u32>) -> impl View {
    view! {
        bsn! {
            #root
            Marker
            on(|_: On<Bump>, mut signals: SignalQuery| {
                let current = *signals.get(&source);
                signals.set(&target, |value| {
                    *value = current + 1;
                });
            })
        }
    }
}

fn read_query_view(source: SignalHandle<u32>) -> impl View {
    view! {
        bsn! {
            #root
            Marker
            on(|_: On<Bump>, signals: ReadSignalQuery, mut seen: ResMut<Seen>| {
                seen.0 = *signals.get(&source);
            })
        }
    }
}

fn copy_system(mut signals: SignalQuery, handles: Res<Handles>) {
    let value = *signals.get(&handles.source);
    signals.set(&handles.target, |target| {
        *target = value;
    });
}

fn spawn_handle_signal(world: &mut bevy_ecs::world::World, owner: Entity, value: u32) -> Entity {
    world.spawn_signal(value, owner).id()
}

#[test]
fn query_methods_accept_outer_handles_in_observers() {
    let mut app = setup_app();
    let (root, target) = {
        let world = app.world_mut();
        let owner = world.spawn_owner().id();
        let source = spawn_handle_signal(world, owner, 4);
        let target = spawn_handle_signal(world, owner, 0);
        let instance: ViewInstance = world
            .run_system_once(
                outer_query_view(
                    SignalHandle::from_entity(source),
                    SignalHandle::from_entity(target),
                )
                .spawn(),
            )
            .unwrap();
        (instance.root().unwrap(), target)
    };

    {
        let world = app.world_mut();
        world.trigger(Bump { entity: root });
    }
    app.update();

    assert_eq!(
        *app.world()
            .entity(target)
            .get::<Signal>()
            .unwrap()
            .get::<u32>(),
        5
    );
}

#[test]
fn read_signal_query_reads_signal_values() {
    let mut app = setup_app();
    let root = {
        let world = app.world_mut();
        let owner = world.spawn_owner().id();
        let source = spawn_handle_signal(world, owner, 7);
        let instance: ViewInstance = world
            .run_system_once(read_query_view(SignalHandle::from_entity(source)).spawn())
            .unwrap();
        instance.root().unwrap()
    };

    {
        let world = app.world_mut();
        world.trigger(Bump { entity: root });
    }
    app.update();

    assert_eq!(app.world().resource::<Seen>().0, 7);
}

#[test]
fn query_methods_accept_borrowed_handles_in_systems() {
    let mut app = setup_app();
    let target = {
        let world = app.world_mut();
        let owner = world.spawn_owner().id();
        let source = spawn_handle_signal(world, owner, 9);
        let target = spawn_handle_signal(world, owner, 0);
        world.insert_resource(Handles {
            source: SignalHandle::from_entity(source),
            target: SignalHandle::from_entity(target),
        });
        target
    };

    app.world_mut().run_system_once(copy_system).unwrap();

    assert_eq!(
        *app.world()
            .entity(target)
            .get::<Signal>()
            .unwrap()
            .get::<u32>(),
        9
    );
}
