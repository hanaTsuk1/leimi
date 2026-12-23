use bevy_app::{App, TaskPoolPlugin};
use bevy_asset::AssetPlugin;
use bevy_ecs::{
    component::Component,
    entity::Entity,
    event::EntityEvent,
    message::{Message, MessageReader},
    observer::On,
    resource::Resource,
    schedule::ScheduleLabel,
    system::{ResMut, RunSystemOnce},
};
use bevy_scene::{ScenePlugin, bsn};
use leimi_reactivity::{EntityHandle, ReactivityPlugin};
use leimi_view::{
    ComposePlugin, View, ViewInstance, ViewPlugin, add_scoped_system_driver, observer, observer_on,
    on_cleanup, on_mount, system, view,
};

#[derive(Component, Default, Clone)]
struct Marker;

#[derive(ScheduleLabel, Debug, Clone, PartialEq, Eq, Hash)]
struct TestSchedule;

#[derive(Resource, Default)]
struct Ticks(u32);

#[derive(EntityEvent)]
struct Bump {
    entity: Entity,
}

#[derive(Resource, Default)]
struct Observed(u32);

#[derive(Resource, Default)]
struct Targeted(u32);

#[derive(Message)]
struct SampleMessage(u32);

#[derive(Resource, Default)]
struct MessageTotal(u32);

#[derive(Resource, Default)]
struct Lifecycle {
    mounted: u32,
    cleaned: u32,
}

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

fn system_view() -> impl View {
    view! {
        system(TestSchedule, |mut ticks: ResMut<Ticks>| {
            ticks.0 += 1;
        });

        bsn! {
            #root
            Marker
        }
    }
}

fn observer_view() -> impl View {
    view! {
        observer(|_: On<Bump>, mut observed: ResMut<Observed>| {
            observed.0 += 1;
        });

        bsn! {
            #root
            Marker
        }
    }
}

fn lifecycle_view() -> impl View {
    view! {
        on_mount(|world, _owner| {
            world.resource_mut::<Lifecycle>().mounted += 1;
        });
        on_cleanup(|world, _owner| {
            world.resource_mut::<Lifecycle>().cleaned += 1;
        });

        bsn! {
            #root
            Marker
        }
    }
}

fn message_system_view() -> impl View {
    view! {
        system(
            TestSchedule,
            |mut reader: MessageReader<SampleMessage>, mut total: ResMut<MessageTotal>| {
                for message in reader.read() {
                    total.0 += message.0;
                }
            },
        );

        bsn! {
            #root
            Marker
        }
    }
}

fn targeted_observer_view(target: EntityHandle) -> impl View {
    view! {
        let observer_target = target.clone();

        observer_on(observer_target, |_: On<Bump>, mut observed: ResMut<Targeted>| {
            observed.0 += 1;
        });

        bsn! {
            #root
            Marker
        }
    }
}

#[test]
fn mount_and_cleanup_hooks_run_with_world_access() {
    let mut app = setup_app();
    app.init_resource::<Lifecycle>();

    let owner = {
        let world = app.world_mut();
        let instance: ViewInstance = world.run_system_once(lifecycle_view().spawn()).unwrap();
        instance.owner()
    };

    assert_eq!(app.world().resource::<Lifecycle>().mounted, 1);
    assert_eq!(app.world().resource::<Lifecycle>().cleaned, 0);

    app.world_mut().entity_mut(owner).despawn();
    app.world_mut().flush();

    assert_eq!(app.world().resource::<Lifecycle>().cleaned, 1);
}

#[test]
fn scoped_system_runs_in_its_schedule_and_stops_on_despawn() {
    let mut app = setup_app();
    add_scoped_system_driver(&mut app, TestSchedule);
    app.init_resource::<Ticks>();

    let owner = {
        let world = app.world_mut();
        let instance: ViewInstance = world.run_system_once(system_view().spawn()).unwrap();
        instance.owner()
    };

    app.world_mut().run_schedule(TestSchedule);
    assert_eq!(app.world().resource::<Ticks>().0, 1);

    app.world_mut().entity_mut(owner).despawn();
    app.world_mut().flush();

    app.world_mut().run_schedule(TestSchedule);
    assert_eq!(app.world().resource::<Ticks>().0, 1);
}

#[test]
fn scoped_system_can_read_messages() {
    let mut app = setup_app();
    app.add_message::<SampleMessage>();
    add_scoped_system_driver(&mut app, TestSchedule);
    app.init_resource::<MessageTotal>();

    let _instance: ViewInstance = {
        let world = app.world_mut();
        world
            .run_system_once(message_system_view().spawn())
            .unwrap()
    };

    // Initialize the system's reader before writing messages.
    app.world_mut().run_schedule(TestSchedule);
    app.world_mut().write_message(SampleMessage(2));
    app.world_mut().write_message(SampleMessage(3));

    app.world_mut().run_schedule(TestSchedule);
    assert_eq!(app.world().resource::<MessageTotal>().0, 5);

    app.world_mut().run_schedule(TestSchedule);
    assert_eq!(app.world().resource::<MessageTotal>().0, 5);
}

#[cfg(feature = "schedule-update")]
#[test]
fn standard_schedule_driver_runs_when_feature_enabled() {
    let mut app = setup_app();
    app.init_resource::<Ticks>();

    let view = {
        let view = view! {
            system(bevy_app::Update, |mut ticks: ResMut<Ticks>| {
                ticks.0 += 1;
            });

            bsn! {
                #root
                Marker
            }
        };
        view
    };

    let _instance: ViewInstance = app
        .world_mut()
        .run_system_once(view.spawn())
        .expect("view should spawn");

    app.update();
    assert_eq!(app.world().resource::<Ticks>().0, 1);
}

#[test]
fn global_observer_stops_on_despawn() {
    let mut app = setup_app();
    app.init_resource::<Observed>();

    let (owner, root) = {
        let world = app.world_mut();
        let instance: ViewInstance = world.run_system_once(observer_view().spawn()).unwrap();
        (instance.owner(), instance.root().unwrap())
    };

    app.world_mut().trigger(Bump { entity: root });
    app.update();
    assert_eq!(app.world().resource::<Observed>().0, 1);

    app.world_mut().entity_mut(owner).despawn();
    app.world_mut().flush();

    app.world_mut().trigger(Bump { entity: root });
    app.update();
    assert_eq!(app.world().resource::<Observed>().0, 1);
}

#[test]
fn targeted_observer_resolves_handle_and_stops_on_despawn() {
    let mut app = setup_app();
    app.init_resource::<Targeted>();

    let target = app.world_mut().spawn_empty().id();
    let owner = {
        let world = app.world_mut();
        let instance: ViewInstance = world
            .run_system_once(targeted_observer_view(EntityHandle::from_entity(target)).spawn())
            .unwrap();
        instance.owner()
    };

    app.world_mut().trigger(Bump { entity: target });
    app.update();
    assert_eq!(app.world().resource::<Targeted>().0, 1);

    app.world_mut().entity_mut(owner).despawn();
    app.world_mut().flush();

    app.world_mut().trigger(Bump { entity: target });
    app.update();
    assert_eq!(app.world().resource::<Targeted>().0, 1);
}
