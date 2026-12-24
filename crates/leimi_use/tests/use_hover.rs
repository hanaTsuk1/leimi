use bevy_app::{App, TaskPoolPlugin};
use bevy_asset::AssetPlugin;
use bevy_ecs::{component::Component, entity::Entity, system::RunSystemOnce};
use bevy_picking::hover::Hovered;
use bevy_scene::{ScenePlugin, bsn};
use leimi::{LeimiPlugin, View, ViewInstance, bind, view};
use leimi_use::{LeimiUsePlugin, use_hover};

#[derive(Component, Default, Clone, Debug, PartialEq)]
struct HoverState(bool);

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

fn hover_view() -> impl View {
    view! {
        let hovered = use_hover(button);
        bsn! {
            #button
            HoverState(bind(hovered))
        }
    }
}

fn hover_state(app: &App, root: Entity) -> bool {
    app.world().entity(root).get::<HoverState>().unwrap().0
}

#[test]
fn tracks_hover_component_changes_and_presence() {
    let mut app = setup_app();
    let instance: ViewInstance = app
        .world_mut()
        .run_system_once(hover_view().spawn())
        .unwrap();
    let root = instance.root().unwrap();

    // The hook installs the optional Hovered component.
    assert!(!app.world().entity(root).get::<Hovered>().unwrap().get());

    app.update();
    assert!(!hover_state(&app, root));

    app.world_mut().entity_mut(root).insert(Hovered(true));
    app.update();
    assert!(hover_state(&app, root));

    app.world_mut().entity_mut(root).remove::<Hovered>();
    app.update();
    assert!(!hover_state(&app, root));

    app.world_mut().entity_mut(root).insert(Hovered(true));
    app.update();
    assert!(hover_state(&app, root));
}
