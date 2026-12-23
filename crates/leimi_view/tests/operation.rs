use bevy_app::{App, TaskPoolPlugin};
use bevy_asset::AssetPlugin;
use bevy_ecs::{
    component::Component,
    entity::Entity,
    event::EntityEvent,
    observer::On,
    resource::Resource,
    schedule::ScheduleLabel,
    system::{In, Res, ResMut, RunSystemOnce},
};
use bevy_scene::{ScenePlugin, bsn, on};
use leimi_reactivity::ReactivityPlugin;
use leimi_view::{
    ComposePlugin, Operation, Operations, View, ViewInstance, ViewPlugin, add_scoped_system_driver,
    operation, system, view,
};

#[derive(Component, Default, Clone)]
struct Marker;

#[derive(ScheduleLabel, Debug, Clone, PartialEq, Eq, Hash)]
struct TestSchedule;

#[derive(EntityEvent)]
struct SendRequest {
    entity: Entity,
    value: u32,
}

#[derive(Resource, Default)]
struct Log(Vec<u32>);

#[derive(Resource, Default)]
struct Stored(Option<Operation<u32>>);

fn setup_app() -> App {
    let mut app = App::new();
    app.add_plugins((
        TaskPoolPlugin::default(),
        AssetPlugin::default(),
        ScenePlugin,
        ReactivityPlugin,
        ViewPlugin,
        ComposePlugin,
    ));
    app
}

fn operation_view() -> impl View {
    view! {
        let push = operation(|In(value): In<u32>, mut log: ResMut<Log>| {
            log.0.push(value);
        });

        bsn! {
            #root
            Marker
            on(|event: On<SendRequest>, mut operations: Operations| {
                operations.send(&push, event.value);
            })
        }
    }
}

fn stored_handle_view() -> impl View {
    view! {
        let push = operation(|In(_): In<u32>, mut log: ResMut<Log>| {
            log.0.push(1);
        });

        system(TestSchedule, move |mut stored: ResMut<Stored>| {
            stored.0 = Some(push.clone());
        });

        bsn! {
            #root
            Marker
        }
    }
}

fn send_stored(mut operations: Operations, stored: Res<Stored>) {
    operations.send(stored.0.as_ref().unwrap(), 7);
}

#[test]
fn each_send_runs_the_handler_once_in_order() {
    let mut app = setup_app();
    app.init_resource::<Log>();

    let (owner, root) = {
        let world = app.world_mut();
        let instance: ViewInstance = world.run_system_once(operation_view().spawn()).unwrap();
        (instance.owner(), instance.root().unwrap())
    };

    for value in [1, 2, 3] {
        app.world_mut().trigger(SendRequest {
            entity: root,
            value,
        });
    }
    app.update();

    assert_eq!(app.world().resource::<Log>().0, vec![1, 2, 3]);

    app.world_mut().entity_mut(owner).despawn();
    app.world_mut().flush();

    app.world_mut().trigger(SendRequest {
        entity: root,
        value: 4,
    });
    app.update();

    assert_eq!(app.world().resource::<Log>().0, vec![1, 2, 3]);
}

#[test]
#[should_panic(expected = "operation target entity")]
fn sending_after_the_view_is_despawned_panics() {
    let mut app = setup_app();
    add_scoped_system_driver(&mut app, TestSchedule);
    app.init_resource::<Log>();
    app.init_resource::<Stored>();

    let owner = {
        let world = app.world_mut();
        let instance: ViewInstance = world.run_system_once(stored_handle_view().spawn()).unwrap();
        instance.owner()
    };

    app.world_mut().run_schedule(TestSchedule);
    assert!(app.world().resource::<Stored>().0.is_some());

    app.world_mut().entity_mut(owner).despawn();
    app.world_mut().flush();

    app.world_mut().run_system_once(send_stored).unwrap();
}
