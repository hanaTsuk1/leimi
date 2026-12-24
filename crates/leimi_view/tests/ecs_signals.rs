use bevy_app::{App, TaskPoolPlugin};
use bevy_asset::AssetPlugin;
use bevy_ecs::{component::Component, resource::Resource, system::RunSystemOnce};
use bevy_scene::{ScenePlugin, bsn};
use leimi_reactivity::{EntityHandle, ReactivityPlugin, ReadSignalHandle};
use leimi_view::{
    ComposePlugin, View, ViewInstance, ViewPlugin, bind, component_signal, on_mount,
    resource_signal, view,
};

#[derive(Component, Clone, Default)]
struct Marker;

#[derive(Component)]
struct Value(u32);

#[derive(Component, Clone, Default)]
struct Shadow(Option<u32>);

#[derive(Resource)]
struct TestResource(u32);

#[derive(Resource, Default)]
struct CapturedComponent(Option<ReadSignalHandle<Option<u32>>>);

#[derive(Resource, Default)]
struct CapturedResource(Option<ReadSignalHandle<Option<u32>>>);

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

fn component_view(target: EntityHandle) -> impl View {
    view! {
        let target = target.clone();
        let value = component_signal(target, |value: Option<&Value>| value.map(|value| value.0));
        let captured = value.clone();

        on_mount(move |world, _owner| {
            world.resource_mut::<CapturedComponent>().0 = Some(captured);
        });

        bsn! {
            #root
            Marker
            Shadow(bind(value))
        }
    }
}

fn resource_view() -> impl View {
    view! {
        let value = resource_signal(|resource: Option<&TestResource>| {
            resource.map(|resource| resource.0)
        });

        on_mount(move |world, _owner| {
            world.resource_mut::<CapturedResource>().0 = Some(value.clone());
        });

        bsn! {
            #root
            Marker
        }
    }
}

fn captured_component(app: &App) -> Option<Option<u32>> {
    app.world()
        .resource::<CapturedComponent>()
        .0
        .as_ref()
        .and_then(|handle| handle.peek(app.world()).copied())
}

fn captured_resource(app: &App) -> Option<Option<u32>> {
    app.world()
        .resource::<CapturedResource>()
        .0
        .as_ref()
        .and_then(|handle| handle.peek(app.world()).copied())
}

#[test]
fn component_signal_tracks_presence_and_changes() {
    let mut app = setup_app();
    app.init_resource::<CapturedComponent>();
    let target = app.world_mut().spawn(Value(7)).id();

    let _instance: ViewInstance = app
        .world_mut()
        .run_system_once(component_view(EntityHandle::from_entity(target)).spawn())
        .unwrap();

    app.update();
    assert_eq!(captured_component(&app), Some(Some(7)));

    app.world_mut()
        .entity_mut(target)
        .get_mut::<Value>()
        .unwrap()
        .0 = 9;
    app.update();
    assert_eq!(captured_component(&app), Some(Some(9)));

    app.world_mut().entity_mut(target).remove::<Value>();
    app.update();
    assert_eq!(captured_component(&app), Some(None));

    app.world_mut().entity_mut(target).insert(Value(11));
    app.update();
    assert_eq!(captured_component(&app), Some(Some(11)));
}

#[test]
fn resource_signal_tracks_presence_and_changes() {
    let mut app = setup_app();
    app.init_resource::<CapturedResource>();
    app.insert_resource(TestResource(5));

    let _instance: ViewInstance = app
        .world_mut()
        .run_system_once(resource_view().spawn())
        .unwrap();

    app.update();
    assert_eq!(captured_resource(&app), Some(Some(5)));

    app.world_mut().resource_mut::<TestResource>().0 = 8;
    app.update();
    assert_eq!(captured_resource(&app), Some(Some(8)));

    app.world_mut().remove_resource::<TestResource>();
    app.update();
    assert_eq!(captured_resource(&app), Some(None));

    app.world_mut().insert_resource(TestResource(12));
    app.update();
    assert_eq!(captured_resource(&app), Some(Some(12)));
}
