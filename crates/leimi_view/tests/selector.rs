use std::sync::atomic::{AtomicUsize, Ordering};

use bevy_app::{App, TaskPoolPlugin};
use bevy_asset::AssetPlugin;
use bevy_ecs::{
    component::Component, hierarchy::Children, resource::Resource, system::RunSystemOnce,
    world::World,
};
use bevy_scene::{ScenePlugin, bsn};
use leimi_reactivity::{
    ReactivityPlugin, ReadSignalHandle, Signal, SignalHandle, WorldReactivityExt,
};
use leimi_view::{
    ListExt, Selector, View, ViewInstance, ViewPlugin, bind, memo, selector, signal, view,
};

#[derive(Component, Default, Clone, Debug, PartialEq)]
struct Label(String);

#[derive(Clone, Debug, PartialEq)]
struct Row {
    id: u32,
    text: String,
}

fn row(id: u32, text: &str) -> Row {
    Row {
        id,
        text: text.to_owned(),
    }
}

#[derive(Resource)]
struct RowRuns(Vec<AtomicUsize>);

impl Default for RowRuns {
    fn default() -> Self {
        Self((0..5).map(|_| AtomicUsize::new(0)).collect())
    }
}

impl RowRuns {
    fn bump(&self, id: u32) {
        self.0[id as usize].fetch_add(1, Ordering::SeqCst);
    }

    fn snapshot(&self) -> Vec<usize> {
        self.0
            .iter()
            .map(|count| count.load(Ordering::SeqCst))
            .collect()
    }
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
    app
}

fn selector_list_view(selected: SignalHandle<u32>) -> impl View {
    view! {
        let items = signal(vec![
            row(1, "one"),
            row(2, "two"),
            row(3, "three"),
            row(4, "four"),
        ]);
        let selector = selector(selected);

        bsn! {
            #root
            Children [
                for row in items.keyed(|row| row.id) {
                    >selector_row(selector.clone(), row)
                }
            ]
        }
    }
}

fn selector_row(selector: Selector<u32>, row: ReadSignalHandle<Row>) -> impl View {
    view! {
        let selected = selector.selected_for(&row, |row| row.id);
        let label = memo(|ctx| {
            let current = row.get(&ctx);
            ctx.resource::<RowRuns>().bump(current.id);
            format!("{}:{}", current.text, selected.get(&ctx))
        });

        bsn! {
            #root
            Label(bind(label))
        }
    }
}

fn selector_tabs_view(selected: SignalHandle<u32>) -> impl View {
    view! {
        let selector = selector(selected);
        let first = selector.selected(0u32);
        let second = selector.selected(1u32);

        bsn! {
            #root
            Children [
                if first { Label("first") }
                --
                if second { Label("second") }
            ]
        }
    }
}

fn labels(world: &mut World) -> Vec<String> {
    let mut labels = world
        .query::<&Label>()
        .iter(world)
        .map(|label| label.0.clone())
        .collect::<Vec<_>>();
    labels.sort();
    labels
}

#[test]
fn selector_updates_only_affected_rows() {
    let mut app = setup_app();
    app.init_resource::<RowRuns>();

    let selection = {
        let world = app.world_mut();
        let owner = world.spawn_owner().id();
        world.spawn_signal(1u32, owner).id()
    };
    let selected = SignalHandle::<u32>::from_entity(selection);

    let _: ViewInstance = app
        .world_mut()
        .run_system_once(selector_list_view(selected).spawn())
        .unwrap();
    app.update();
    app.update();

    assert_eq!(
        app.world().resource::<RowRuns>().snapshot(),
        [0, 1, 1, 1, 1]
    );
    assert_eq!(
        labels(app.world_mut()),
        ["four:false", "one:true", "three:false", "two:false"]
    );

    {
        let world = app.world_mut();
        let mut signal = world.get_mut::<Signal>(selection).unwrap();
        *signal.get_mut::<u32>() = 2;
    }
    app.update();

    assert_eq!(
        app.world().resource::<RowRuns>().snapshot(),
        [0, 2, 2, 1, 1]
    );
    assert_eq!(
        labels(app.world_mut()),
        ["four:false", "one:false", "three:false", "two:true"]
    );

    {
        let world = app.world_mut();
        let mut signal = world.get_mut::<Signal>(selection).unwrap();
        *signal.get_mut::<u32>() = 2;
    }
    app.update();

    assert_eq!(
        app.world().resource::<RowRuns>().snapshot(),
        [0, 2, 2, 1, 1]
    );
}

#[test]
fn selector_memos_drive_conditions() {
    let mut app = setup_app();

    let selection = {
        let world = app.world_mut();
        let owner = world.spawn_owner().id();
        world.spawn_signal(0u32, owner).id()
    };
    let selected = SignalHandle::<u32>::from_entity(selection);

    let _: ViewInstance = app
        .world_mut()
        .run_system_once(selector_tabs_view(selected).spawn())
        .unwrap();
    app.update();
    app.update();
    assert_eq!(labels(app.world_mut()), ["first"]);

    {
        let world = app.world_mut();
        let mut signal = world.get_mut::<Signal>(selection).unwrap();
        *signal.get_mut::<u32>() = 1;
    }
    app.update();
    assert_eq!(labels(app.world_mut()), ["second"]);
}
