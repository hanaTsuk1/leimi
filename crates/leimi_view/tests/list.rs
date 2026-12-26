use std::collections::{BTreeSet, HashSet, VecDeque};

use bevy_app::{App, TaskPoolPlugin};
use bevy_asset::AssetPlugin;
use bevy_ecs::{
    component::Component,
    entity::Entity,
    hierarchy::Children,
    query::{With, Without},
    system::RunSystemOnce,
    world::World,
};
use bevy_scene::{ScenePlugin, bsn, bsn_list};
use leimi_reactivity::{
    Effect, Memo, ReactivityPlugin, ReadSignalHandle, Signal, SignalHandle, WorldReactivityExt,
};
use leimi_view::{
    ListCollection, ListExt, View, ViewInstance, ViewPlugin, bind, memo, signal, view,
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

fn settle(app: &mut App) {
    app.update();
    app.update();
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

fn row_view(row: ReadSignalHandle<Row>) -> impl View {
    view! {
        let local = signal(0u32);
        let text = memo(|ctx| {
            let current = row.get(&ctx);
            let local_value = *local.get(&ctx);
            format!("{}:{local_value}", current.text)
        });

        bsn! {
            #root
            Label(bind(text))
        }
    }
}

fn list_view() -> impl View {
    view! {
        let items = signal(vec![row(1, "one"), row(2, "two")]);

        bsn! {
            #root
            Children [
                #head
                Label("head")
                --
                for row in items.keyed(|row| row.id) {
                    >row_view(row)
                }
                --
                #tail
                Label("tail")
            ]
        }
    }
}

fn root_labels(world: &mut World, root: Entity) -> Vec<String> {
    world
        .entity(root)
        .get::<Children>()
        .unwrap()
        .iter()
        .filter_map(|&child| {
            world
                .entity(child)
                .get::<Label>()
                .map(|label| label.0.clone())
        })
        .collect()
}

fn subtree_labels(world: &mut World, root: Entity) -> Vec<String> {
    let mut labels = Vec::new();
    if let Some(label) = world.entity(root).get::<Label>() {
        labels.push(label.0.clone());
    }
    let children = world
        .entity(root)
        .get::<Children>()
        .map(|children| children.to_vec())
        .unwrap_or_default();
    for child in children {
        labels.extend(subtree_labels(world, child));
    }
    labels
}

fn bool_signal(world: &mut World) -> Entity {
    world
        .query_filtered::<Entity, (With<Signal>, Without<Memo>)>()
        .iter(world)
        .find(|&entity| {
            world
                .entity(entity)
                .get::<Signal>()
                .is_some_and(|signal| signal.try_get::<bool>().is_some())
        })
        .expect("bool signal should exist")
}

fn set_bool(world: &mut World, value: bool) {
    let entity = bool_signal(world);
    *world
        .entity_mut(entity)
        .get_mut::<Signal>()
        .unwrap()
        .get_mut::<bool>() = value;
}

fn items_signal(world: &mut World) -> Entity {
    world
        .query_filtered::<Entity, (With<Signal>, Without<Memo>)>()
        .iter(world)
        .find(|&entity| {
            world
                .entity(entity)
                .get::<Signal>()
                .is_some_and(|signal| signal.try_get::<Vec<Row>>().is_some())
        })
        .expect("items signal should exist")
}

fn set_items(world: &mut World, items: Vec<Row>) {
    let entity = items_signal(world);
    world
        .entity_mut(entity)
        .get_mut::<Signal>()
        .unwrap()
        .get_mut::<Vec<Row>>()
        .clone_from(&items);
}

fn row_state_entities(world: &mut World) -> Vec<Entity> {
    world
        .query_filtered::<Entity, (With<Signal>, Without<Memo>)>()
        .iter(world)
        .filter(|&entity| {
            world
                .entity(entity)
                .get::<Signal>()
                .is_some_and(|signal| signal.try_get::<u32>().is_some())
        })
        .collect()
}

fn set_all_row_states(world: &mut World, value: u32) {
    for entity in row_state_entities(world) {
        *world
            .entity_mut(entity)
            .get_mut::<Signal>()
            .unwrap()
            .get_mut::<u32>() = value;
    }
}

fn item_state_count(world: &mut World) -> usize {
    row_state_entities(world).len()
}

fn reactivity_counts(world: &mut World) -> (usize, usize, usize) {
    (
        world
            .query_filtered::<Entity, (With<Signal>, Without<Memo>)>()
            .iter(world)
            .count(),
        world.query::<&Memo>().iter(world).count(),
        world.query::<&Effect>().iter(world).count(),
    )
}

#[test]
fn list_collection_accepts_shared_reference_iterables() {
    fn assert_list<C: ListCollection>() {}

    assert_list::<Vec<i32>>();
    assert_list::<VecDeque<i32>>();
    assert_list::<BTreeSet<i32>>();
    assert_list::<HashSet<i32>>();
    assert_list::<Box<[i32]>>();
    assert_list::<[i32; 2]>();
}

#[test]
fn list_mounts_and_updates_same_key_without_remounting() {
    let mut app = setup_app();
    let root = {
        let world = app.world_mut();
        let instance: ViewInstance = world.run_system_once(list_view().spawn()).unwrap();
        instance.root().unwrap()
    };

    settle(&mut app);
    assert_eq!(
        root_labels(app.world_mut(), root),
        ["head", "one:0", "two:0", "tail"]
    );
    assert_eq!(item_state_count(app.world_mut()), 2);

    set_all_row_states(app.world_mut(), 5);
    settle(&mut app);
    assert_eq!(
        root_labels(app.world_mut(), root),
        ["head", "one:5", "two:5", "tail"]
    );

    set_items(app.world_mut(), vec![row(2, "TWO")]);
    settle(&mut app);
    assert_eq!(
        root_labels(app.world_mut(), root),
        ["head", "TWO:5", "tail"]
    );
    assert_eq!(item_state_count(app.world_mut()), 1);

    set_items(app.world_mut(), vec![row(2, "TWO"), row(3, "three")]);
    settle(&mut app);
    assert_eq!(
        root_labels(app.world_mut(), root),
        ["head", "TWO:5", "three:0", "tail"]
    );
    assert_eq!(item_state_count(app.world_mut()), 2);
}

#[test]
fn list_reorders_roots_and_cleans_up_removed_entries() {
    let mut app = setup_app();
    let root = {
        let world = app.world_mut();
        let instance: ViewInstance = world.run_system_once(list_view().spawn()).unwrap();
        instance.root().unwrap()
    };

    settle(&mut app);
    set_all_row_states(app.world_mut(), 7);
    settle(&mut app);
    assert_eq!(
        root_labels(app.world_mut(), root),
        ["head", "one:7", "two:7", "tail"]
    );

    set_items(app.world_mut(), vec![row(2, "two"), row(1, "one")]);
    settle(&mut app);
    assert_eq!(
        root_labels(app.world_mut(), root),
        ["head", "two:7", "one:7", "tail"]
    );
    assert_eq!(item_state_count(app.world_mut()), 2);

    set_items(app.world_mut(), vec![row(1, "one")]);
    settle(&mut app);
    assert_eq!(
        root_labels(app.world_mut(), root),
        ["head", "one:7", "tail"]
    );
    assert_eq!(item_state_count(app.world_mut()), 1);

    // Re-adding a previously removed key creates a fresh item.
    set_items(app.world_mut(), vec![row(1, "one"), row(2, "two")]);
    settle(&mut app);
    assert_eq!(
        root_labels(app.world_mut(), root),
        ["head", "one:7", "two:0", "tail"]
    );
    assert_eq!(item_state_count(app.world_mut()), 2);

    set_items(app.world_mut(), vec![]);
    settle(&mut app);
    assert_eq!(root_labels(app.world_mut(), root), ["head", "tail"]);
    assert_eq!(item_state_count(app.world_mut()), 0);

    set_items(app.world_mut(), vec![row(4, "four")]);
    settle(&mut app);
    assert_eq!(
        root_labels(app.world_mut(), root),
        ["head", "four:0", "tail"]
    );
    assert_eq!(item_state_count(app.world_mut()), 1);
}

#[test]
fn list_source_can_be_a_memo() {
    fn memo_list_view() -> impl View {
        view! {
            let base = signal(vec![row(1, "one")]);
            let items = memo(|ctx| base.get(&ctx).clone());

            bsn! {
                #root
                Children [
                    for row in items.keyed(|row| row.id) {
                        >row_view(row)
                    }
                ]
            }
        }
    }

    let mut app = setup_app();
    let root = {
        let world = app.world_mut();
        let instance: ViewInstance = world.run_system_once(memo_list_view().spawn()).unwrap();
        instance.root().unwrap()
    };
    settle(&mut app);
    assert_eq!(root_labels(app.world_mut(), root), ["one:0"]);

    let base = app
        .world_mut()
        .query_filtered::<Entity, (With<Signal>, Without<Memo>)>()
        .iter(app.world())
        .find(|&entity| {
            app.world()
                .entity(entity)
                .get::<Signal>()
                .is_some_and(|signal| signal.try_get::<Vec<Row>>().is_some())
        })
        .unwrap();
    app.world_mut()
        .entity_mut(base)
        .get_mut::<Signal>()
        .unwrap()
        .get_mut::<Vec<Row>>()
        .clone_from(&vec![row(1, "ONE"), row(2, "two")]);
    settle(&mut app);
    assert_eq!(root_labels(app.world_mut(), root), ["ONE:0", "two:0"]);
}

#[test]
fn list_and_conditional_slots_share_placement() {
    fn mixed_view() -> impl View {
        view! {
            let show = signal(true);
            let items = signal(vec![row(1, "one"), row(2, "two")]);

            bsn! {
                #root
                Children [
                    #head
                    Label("head")
                    --
                    if show {
                        #shown
                        Label("shown")
                    }
                    --
                    for row in items.keyed(|row| row.id) {
                        >row_view(row)
                    }
                    --
                    #tail
                    Label("tail")
                ]
            }
        }
    }

    let mut app = setup_app();
    let root = {
        let world = app.world_mut();
        let instance: ViewInstance = world.run_system_once(mixed_view().spawn()).unwrap();
        instance.root().unwrap()
    };

    settle(&mut app);
    assert_eq!(
        root_labels(app.world_mut(), root),
        ["head", "shown", "one:0", "two:0", "tail"]
    );

    set_bool(app.world_mut(), false);
    settle(&mut app);
    assert_eq!(
        root_labels(app.world_mut(), root),
        ["head", "one:0", "two:0", "tail"]
    );

    set_items(app.world_mut(), vec![row(2, "two"), row(3, "three")]);
    settle(&mut app);
    assert_eq!(
        root_labels(app.world_mut(), root),
        ["head", "two:0", "three:0", "tail"]
    );

    set_bool(app.world_mut(), true);
    settle(&mut app);
    assert_eq!(
        root_labels(app.world_mut(), root),
        ["head", "shown", "two:0", "three:0", "tail"]
    );

    set_items(app.world_mut(), vec![]);
    settle(&mut app);
    assert_eq!(
        root_labels(app.world_mut(), root),
        ["head", "shown", "tail"]
    );
}

fn row_view_with_counter(row: ReadSignalHandle<Row>, counter: SignalHandle<u32>) -> impl View {
    view! {
        let text = memo(|ctx| {
            let current = row.get(&ctx);
            let value = *counter.get(&ctx);
            format!("{}:{value}", current.text)
        });

        bsn! {
            #root
            Label(bind(text))
        }
    }
}

#[test]
fn list_item_factory_captures_parent_handles() {
    fn captured_list_view() -> impl View {
        view! {
            let counter = signal(10u32);
            let items = signal(vec![row(1, "one"), row(2, "two")]);

            bsn! {
                #root
                Children [
                    for row in items.keyed(|row| row.id) {
                        >row_view_with_counter(row, counter)
                    }
                ]
            }
        }
    }

    let mut app = setup_app();
    let root = {
        let world = app.world_mut();
        let instance: ViewInstance = world.run_system_once(captured_list_view().spawn()).unwrap();
        instance.root().unwrap()
    };

    settle(&mut app);
    assert_eq!(root_labels(app.world_mut(), root), ["one:10", "two:10"]);

    // The row item factory cloned the parent handle for each item; updating it
    // reaches every mounted row without remounting them.
    let counter = app
        .world_mut()
        .query_filtered::<Entity, (With<Signal>, Without<Memo>)>()
        .iter(app.world())
        .find(|&entity| {
            app.world()
                .entity(entity)
                .get::<Signal>()
                .is_some_and(|signal| signal.try_get::<u32>().is_some())
        })
        .expect("counter signal should exist");
    *app.world_mut()
        .entity_mut(counter)
        .get_mut::<Signal>()
        .unwrap()
        .get_mut::<u32>() = 20;
    settle(&mut app);
    assert_eq!(root_labels(app.world_mut(), root), ["one:20", "two:20"]);
}

#[test]
fn list_can_live_inside_a_conditional_branch() {
    fn nested_view() -> impl View {
        view! {
            let show = signal(true);
            let items = signal(vec![row(1, "one"), row(2, "two")]);

            bsn! {
                #root
                Children [
                    if show {
                        #branch
                        Label("branch")
                        Children [
                            for row in items.keyed(|row| row.id) {
                                >row_view(row)
                            }
                        ]
                    }
                ]
            }
        }
    }

    let mut app = setup_app();
    let root = {
        let world = app.world_mut();
        let instance: ViewInstance = world.run_system_once(nested_view().spawn()).unwrap();
        instance.root().unwrap()
    };

    // One extra frame because the branch's list slot is created after the
    // branch itself has been mounted.
    app.update();
    app.update();
    app.update();
    assert_eq!(root_labels(app.world_mut(), root), ["branch"]);
    let branch = *app
        .world_mut()
        .entity(root)
        .get::<Children>()
        .unwrap()
        .iter()
        .next()
        .unwrap();
    assert_eq!(root_labels(app.world_mut(), branch), ["one:0", "two:0"]);
    assert_eq!(item_state_count(app.world_mut()), 2);

    set_all_row_states(app.world_mut(), 6);
    settle(&mut app);
    assert_eq!(root_labels(app.world_mut(), branch), ["one:6", "two:6"]);

    set_items(app.world_mut(), vec![row(2, "TWO")]);
    settle(&mut app);
    assert_eq!(root_labels(app.world_mut(), branch), ["TWO:6"]);
    assert_eq!(item_state_count(app.world_mut()), 1);

    set_bool(app.world_mut(), false);
    settle(&mut app);
    assert!(app.world_mut().entity(root).get::<Children>().is_none());
    assert_eq!(item_state_count(app.world_mut()), 0);
}

fn conditional_list(items: SignalHandle<Vec<Row>>) -> impl View {
    view! {
        let show = signal(true);

        bsn! {
            #root
            Children [
                if show {
                    #branch
                    Label("branch")
                    Children [
                        for row in items.keyed(|row| row.id) {
                            >row_view(row)
                        }
                    ]
                }
            ]
        }
    }
}

#[test]
fn list_source_argument_inside_conditional_branch() {
    let mut app = setup_app();

    let items = {
        let world = app.world_mut();
        let owner = world.spawn_owner().id();
        let signal = world.spawn_signal(vec![row(1, "one")], owner).id();
        SignalHandle::from_entity(signal)
    };

    let root = {
        let world = app.world_mut();
        let instance: ViewInstance = world
            .run_system_once(conditional_list(items).spawn())
            .unwrap();
        instance.root().unwrap()
    };

    app.update();
    app.update();
    app.update();
    assert_eq!(subtree_labels(app.world_mut(), root), ["branch", "one:0"]);
}

#[test]
fn top_level_list_roots_are_owned_by_hidden_owner() {
    fn top_level_list_view() -> impl View {
        view! {
            let items = signal(vec![row(1, "one"), row(2, "two")]);
            bsn_list! {
                for row in items.keyed(|row| row.id) {
                    >row_view(row)
                }
            }
        }
    }

    let mut app = setup_app();
    let instance: ViewInstance = {
        let world = app.world_mut();
        world
            .run_system_once(top_level_list_view().spawn())
            .unwrap()
    };
    let owner = instance.owner();
    settle(&mut app);

    let labels = |world: &mut World| {
        let mut labels = world
            .query::<&Label>()
            .iter(world)
            .map(|label| label.0.clone())
            .collect::<Vec<_>>();
        labels.sort();
        labels
    };
    assert_eq!(labels(app.world_mut()), ["one:0", "two:0"]);
    assert_eq!(item_state_count(app.world_mut()), 2);

    // Remove one item; the other root and its state remain.
    let items = items_signal(app.world_mut());
    app.world_mut()
        .entity_mut(items)
        .get_mut::<Signal>()
        .unwrap()
        .get_mut::<Vec<Row>>()
        .clone_from(&vec![row(2, "two")]);
    settle(&mut app);
    assert_eq!(labels(app.world_mut()), ["two:0"]);
    assert_eq!(item_state_count(app.world_mut()), 1);

    app.world_mut().entity_mut(owner).despawn();
    app.world_mut().flush();
    assert_eq!(labels(app.world_mut()), Vec::<String>::new());
    assert_eq!(reactivity_counts(app.world_mut()), (0, 0, 0));
}

fn spawn_root(app: &mut App, view: impl View) -> Entity {
    let world = app.world_mut();
    let instance: ViewInstance = world.run_system_once(view.spawn()).unwrap();
    instance.root().unwrap()
}

fn usize_signal_count(world: &mut World) -> usize {
    world
        .query_filtered::<Entity, (With<Signal>, Without<Memo>)>()
        .iter(world)
        .filter(|&entity| {
            world
                .entity(entity)
                .get::<Signal>()
                .is_some_and(|signal| signal.try_get::<usize>().is_some())
        })
        .count()
}

fn row_view_with_index(row: ReadSignalHandle<Row>, index: ReadSignalHandle<usize>) -> impl View {
    view! {
        let local = signal(0u32);
        let text = memo(|ctx| {
            let current = row.get(&ctx);
            let position = *index.get(&ctx);
            let local_value = *local.get(&ctx);
            format!("{position}:{}:{local_value}", current.text)
        });

        bsn! {
            #root
            Label(bind(text))
        }
    }
}

fn keyed_index_list_view() -> impl View {
    view! {
        let items = signal(vec![row(1, "one"), row(2, "two"), row(3, "three")]);

        bsn! {
            #root
            Children [
                #head
                Label("head")
                --
                for (row, index) in items.keyed(|row| row.id) {
                    >row_view_with_index(row, index)
                }
                --
                #tail
                Label("tail")
            ]
        }
    }
}

#[test]
fn keyed_list_index_signal_follows_position_and_preserves_rows() {
    let mut app = setup_app();
    let root = spawn_root(&mut app, keyed_index_list_view());
    settle(&mut app);
    assert_eq!(
        root_labels(app.world_mut(), root),
        ["head", "0:one:0", "1:two:0", "2:three:0", "tail"]
    );
    assert_eq!(usize_signal_count(app.world_mut()), 3);

    set_all_row_states(app.world_mut(), 4);
    settle(&mut app);
    assert_eq!(
        root_labels(app.world_mut(), root),
        ["head", "0:one:4", "1:two:4", "2:three:4", "tail"]
    );

    set_items(app.world_mut(), vec![row(3, "three"), row(1, "one")]);
    settle(&mut app);
    assert_eq!(
        root_labels(app.world_mut(), root),
        ["head", "0:three:4", "1:one:4", "tail"]
    );
    assert_eq!(usize_signal_count(app.world_mut()), 2);

    set_items(
        app.world_mut(),
        vec![row(2, "two"), row(3, "THREE"), row(1, "one")],
    );
    settle(&mut app);
    assert_eq!(
        root_labels(app.world_mut(), root),
        ["head", "0:two:0", "1:THREE:4", "2:one:4", "tail"]
    );
    assert_eq!(usize_signal_count(app.world_mut()), 3);

    set_items(app.world_mut(), vec![]);
    settle(&mut app);
    assert_eq!(root_labels(app.world_mut(), root), ["head", "tail"]);
    assert_eq!(usize_signal_count(app.world_mut()), 0);
    assert_eq!(item_state_count(app.world_mut()), 0);
}

#[test]
fn keyed_list_without_index_does_not_spawn_index_signals() {
    let mut app = setup_app();
    let root = spawn_root(&mut app, list_view());
    settle(&mut app);
    assert_eq!(
        root_labels(app.world_mut(), root),
        ["head", "one:0", "two:0", "tail"]
    );
    assert_eq!(usize_signal_count(app.world_mut()), 0);
}

fn wildcard_index_list_view() -> impl View {
    view! {
        let items = signal(vec![row(1, "one"), row(2, "two")]);

        bsn! {
            #root
            Children [
                for (row, _) in items.keyed(|row| row.id) {
                    >row_view(row)
                }
            ]
        }
    }
}

#[test]
fn keyed_list_accepts_wildcard_index_binding() {
    let mut app = setup_app();
    let root = spawn_root(&mut app, wildcard_index_list_view());
    settle(&mut app);
    assert_eq!(root_labels(app.world_mut(), root), ["one:0", "two:0"]);
    assert_eq!(usize_signal_count(app.world_mut()), 0);
}

fn position_row(row: ReadSignalHandle<Row>, index: usize) -> impl View {
    view! {
        let local = signal(index as u32);
        let text = memo(|ctx| {
            let current = row.get(&ctx);
            let local_value = *local.get(&ctx);
            format!("{index}:{}:{local_value}", current.text)
        });

        bsn! {
            #root
            Label(bind(text))
        }
    }
}

fn indexed_list_view() -> impl View {
    view! {
        let items = signal(vec![row(1, "one"), row(2, "two")]);

        bsn! {
            #root
            Children [
                #head
                Label("head")
                --
                for (row, index) in items.indexed() {
                    >position_row(row, index)
                }
                --
                #tail
                Label("tail")
            ]
        }
    }
}

#[test]
fn indexed_list_reuses_rows_by_position() {
    let mut app = setup_app();
    let root = spawn_root(&mut app, indexed_list_view());
    settle(&mut app);
    assert_eq!(
        root_labels(app.world_mut(), root),
        ["head", "0:one:0", "1:two:1", "tail"]
    );
    assert_eq!(usize_signal_count(app.world_mut()), 0);
    assert_eq!(item_state_count(app.world_mut()), 2);

    set_items(app.world_mut(), vec![row(2, "two"), row(1, "one")]);
    settle(&mut app);
    assert_eq!(
        root_labels(app.world_mut(), root),
        ["head", "0:two:0", "1:one:1", "tail"]
    );
    assert_eq!(item_state_count(app.world_mut()), 2);

    set_items(app.world_mut(), vec![row(2, "TWO")]);
    settle(&mut app);
    assert_eq!(
        root_labels(app.world_mut(), root),
        ["head", "0:TWO:0", "tail"]
    );
    assert_eq!(item_state_count(app.world_mut()), 1);

    set_items(app.world_mut(), vec![row(3, "three"), row(4, "four")]);
    settle(&mut app);
    assert_eq!(
        root_labels(app.world_mut(), root),
        ["head", "0:three:0", "1:four:1", "tail"]
    );
    assert_eq!(item_state_count(app.world_mut()), 2);
}

fn static_row(row: Row, index: usize) -> impl View {
    view! {
        bsn! {
            #root
            Label({format!("{index}:{}", row.text)})
        }
    }
}

fn static_list_view() -> impl View {
    view! {
        let rows = vec![row(1, "one"), row(2, "two")];

        bsn! {
            #root
            Children [
                #head
                Label("head")
                --
                for (row, index) in rows {
                    >static_row(row, index)
                }
                --
                #tail
                Label("tail")
            ]
        }
    }
}

#[test]
fn static_list_mounts_plain_items_without_signals() {
    let mut app = setup_app();
    let root = spawn_root(&mut app, static_list_view());
    settle(&mut app);
    assert_eq!(
        root_labels(app.world_mut(), root),
        ["head", "0:one", "1:two", "tail"]
    );
    assert_eq!(reactivity_counts(app.world_mut()), (0, 0, 0));
}

fn static_list_argument_view(rows: Vec<Row>) -> impl View {
    view! {
        bsn! {
            #root
            Children [
                for (row, index) in rows {
                    >static_row(row, index)
                }
            ]
        }
    }
}

#[test]
fn static_list_accepts_a_view_argument() {
    let mut app = setup_app();
    let rows = vec![row(1, "one"), row(2, "two")];
    let root = spawn_root(&mut app, static_list_argument_view(rows));
    settle(&mut app);
    assert_eq!(root_labels(app.world_mut(), root), ["0:one", "1:two"]);
    assert_eq!(reactivity_counts(app.world_mut()), (0, 0, 0));
}
