use bevy_app::{App, TaskPoolPlugin};
use bevy_asset::AssetPlugin;
use bevy_ecs::{
    component::Component, entity::Entity, event::EntityEvent, observer::On, system::RunSystemOnce,
};
use bevy_math::Vec2;
use bevy_scene::{ScenePlugin, bsn, on};
use bevy_window::{PrimaryWindow, Window};
use leimi::{LeimiPlugin, Operations, View, ViewInstance, bind, view};
use leimi_use::{LeimiUsePlugin, use_window_size};

#[derive(Component, Default, Clone, Debug, PartialEq)]
struct Size(Vec2);

#[derive(EntityEvent)]
struct ResizeRequest {
    entity: Entity,
    size: Vec2,
}

fn setup_app() -> App {
    let mut app = App::new();
    app.add_plugins((
        TaskPoolPlugin::default(),
        AssetPlugin::default(),
        ScenePlugin,
        LeimiPlugin,
        LeimiUsePlugin,
    ));
    app
}

fn window_view() -> impl View {
    view! {
        let window = use_window_size();
        let size = window.size;
        let set_size = window.set_size;

        bsn! {
            #root
            Size(bind(size))
            on(|event: On<ResizeRequest>, mut operations: Operations| {
                operations.send(&set_size, event.size);
            })
        }
    }
}

#[test]
fn tracks_the_primary_window_size() {
    let mut app = setup_app();
    let window_entity = app
        .world_mut()
        .spawn((Window::default(), PrimaryWindow))
        .id();
    let instance: ViewInstance = app
        .world_mut()
        .run_system_once(window_view().spawn())
        .unwrap();

    // First update registers the hook; the second one synchronizes the signal.
    app.update();
    app.update();

    let expected = app
        .world()
        .entity(window_entity)
        .get::<Window>()
        .unwrap()
        .size();
    let actual = app
        .world()
        .entity(instance.root().unwrap())
        .get::<Size>()
        .unwrap()
        .0;
    assert_eq!(actual, expected);
}

#[test]
fn operation_resizes_the_window_and_the_signal_follows() {
    let mut app = setup_app();
    let window_entity = app
        .world_mut()
        .spawn((Window::default(), PrimaryWindow))
        .id();
    let instance: ViewInstance = app
        .world_mut()
        .run_system_once(window_view().spawn())
        .unwrap();
    let root = instance.root().unwrap();
    app.update();
    app.update();

    let target = Vec2::new(800., 600.);
    app.world_mut().trigger(ResizeRequest {
        entity: root,
        size: target,
    });
    app.update();
    app.update();

    let window = app.world().entity(window_entity).get::<Window>().unwrap();
    assert_eq!(window.size(), target);
    let size = app.world().entity(root).get::<Size>().unwrap().0;
    assert_eq!(size, target);
}
