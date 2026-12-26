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
use leimi_reactivity::{Memo, ReactivityPlugin, ReadSignalHandle, Signal};
use leimi_view::{
    ContextHandle, ListExt, View, ViewInstance, ViewPlugin, bind, context, context_key, memo,
    provide_context, signal, try_use_context, use_context, view,
};

#[derive(Component, Default, Clone, Debug, PartialEq)]
struct Label(String);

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

fn spawn_view(world: &mut World, view: impl View) -> Entity {
    let instance: ViewInstance = world.run_system_once(view.spawn()).unwrap();
    instance.owner()
}

fn label_texts(world: &mut World) -> Vec<String> {
    world
        .query::<&Label>()
        .iter(world)
        .map(|label| label.0.clone())
        .collect()
}

fn signal_entity<T: Send + Sync + 'static>(world: &mut World) -> Entity {
    world
        .query_filtered::<Entity, (With<Signal>, Without<Memo>)>()
        .iter(world)
        .find(|&entity| {
            world
                .entity(entity)
                .get::<Signal>()
                .is_some_and(|signal| signal.try_get::<T>().is_some())
        })
        .expect("expected signal")
}

fn set_bool_signal(world: &mut World, value: bool) {
    let entity = signal_entity::<bool>(world);
    *world
        .entity_mut(entity)
        .get_mut::<Signal>()
        .unwrap()
        .get_mut::<bool>() = value;
}

context_key!(DESCENDANT_VALUE, u32);

fn descendant_provider() -> impl View {
    view! {
        provide_context(&DESCENDANT_VALUE, 7u32);

        bsn! {
            #root
            Children [ >middle_view() ]
        }
    }
}

fn middle_view() -> impl View {
    view! {
        bsn! {
            #root
            Children [ >descendant_leaf() ]
        }
    }
}

fn descendant_leaf() -> impl View {
    view! {
        let value = use_context(&DESCENDANT_VALUE);
        let text = format!("value={value}");

        bsn! {
            #root
            Label(text)
        }
    }
}

#[test]
fn context_is_inherited_by_descendants() {
    let mut app = setup_app();
    let root = spawn_view(app.world_mut(), descendant_provider());

    let world = app.world_mut();
    assert_eq!(label_texts(world), ["value=7"]);
    world.entity_mut(root).despawn();
    world.flush();
}

context_key!(MISSING_VALUE, u32);

fn missing_provider_view() -> impl View {
    view! {
        let value = use_context(&MISSING_VALUE);
        let text = format!("{value}");

        bsn! {
            #root
            Label(text)
        }
    }
}

fn optional_provider_view() -> impl View {
    view! {
        let value = try_use_context(&MISSING_VALUE);
        let text = value.map_or_else(|| "none".to_owned(), |value| value.to_string());

        bsn! {
            #root
            Label(text)
        }
    }
}

#[test]
#[should_panic(expected = "no provider for context")]
fn missing_provider_panics() {
    let mut app = setup_app();
    spawn_view(app.world_mut(), missing_provider_view());
}

#[test]
fn try_use_context_returns_none_without_provider() {
    let mut app = setup_app();
    spawn_view(app.world_mut(), optional_provider_view());

    assert_eq!(label_texts(app.world_mut()), ["none"]);
}

context_key!(SHADOW_VALUE, u32);

fn shadow_leaf() -> impl View {
    view! {
        let value = use_context(&SHADOW_VALUE);
        let text = format!("{value}");

        bsn! {
            #root
            Label(text)
        }
    }
}

fn shadow_inner() -> impl View {
    view! {
        provide_context(&SHADOW_VALUE, 2u32);

        bsn! {
            #root
            Children [ >shadow_leaf() ]
        }
    }
}

fn shadow_outer() -> impl View {
    view! {
        provide_context(&SHADOW_VALUE, 1u32);

        bsn! {
            #root
            Children [
                >shadow_inner()
                --
                >shadow_leaf()
            ]
        }
    }
}

#[test]
fn inner_provider_shadows_outer_provider() {
    let mut app = setup_app();
    spawn_view(app.world_mut(), shadow_outer());

    let labels = label_texts(app.world_mut());
    assert_eq!(labels.len(), 2, "unexpected labels: {labels:?}");
    assert!(
        labels.contains(&"1".to_owned()),
        "unexpected labels: {labels:?}"
    );
    assert!(
        labels.contains(&"2".to_owned()),
        "unexpected labels: {labels:?}"
    );
}

context_key!(SAME_RECIPE_VALUE, u32);

fn same_recipe_view() -> impl View {
    view! {
        provide_context(&SAME_RECIPE_VALUE, 11u32);
        let value = use_context(&SAME_RECIPE_VALUE);
        let text = format!("{value}");

        bsn! {
            #root
            Label(text)
        }
    }
}

#[test]
fn provider_is_visible_in_the_same_recipe_after_providing() {
    let mut app = setup_app();
    spawn_view(app.world_mut(), same_recipe_view());

    assert_eq!(label_texts(app.world_mut()), ["11"]);
}

context_key!(DUPLICATE_VALUE, u32);

fn duplicate_provider_view() -> impl View {
    view! {
        provide_context(&DUPLICATE_VALUE, 1u32);
        provide_context(&DUPLICATE_VALUE, 2u32);

        bsn! {
            #root
            Label("duplicate")
        }
    }
}

#[test]
#[should_panic(expected = "already provided")]
fn providing_the_same_context_twice_in_one_view_panics() {
    let mut app = setup_app();
    spawn_view(app.world_mut(), duplicate_provider_view());
}

fn local_context_leaf(handle: ContextHandle<u32>) -> impl View {
    view! {
        let value = use_context(&handle);
        let text = format!("{value}");

        bsn! {
            #root
            Label(text)
        }
    }
}

fn local_context_view() -> impl View {
    view! {
        let handle = context(21u32);

        bsn! {
            #root
            Children [
                >local_context_leaf(handle)
                --
                >local_context_leaf(handle)
            ]
        }
    }
}

#[test]
fn context_sugar_creates_a_handle_that_can_be_shared() {
    let mut app = setup_app();
    spawn_view(app.world_mut(), local_context_view());

    let labels = label_texts(app.world_mut());
    assert_eq!(labels.len(), 2, "unexpected labels: {labels:?}");
    assert!(
        labels.iter().all(|label| label == "21"),
        "unexpected labels: {labels:?}"
    );
}

context_key!(REACTIVE_VALUE, ReadSignalHandle<u32>);

fn reactive_provider() -> impl View {
    view! {
        let value = signal(1u32);
        provide_context(&REACTIVE_VALUE, value.read());

        bsn! {
            #root
            Children [ >reactive_leaf() ]
        }
    }
}

fn reactive_leaf() -> impl View {
    view! {
        let value = use_context(&REACTIVE_VALUE);
        let text = memo(|ctx| value.get(&ctx).to_string());

        bsn! {
            #root
            Label(bind(text))
        }
    }
}

#[test]
fn reactive_context_value_tracks_its_signal() {
    let mut app = setup_app();
    spawn_view(app.world_mut(), reactive_provider());
    app.update();
    assert_eq!(label_texts(app.world_mut()), ["1"]);

    {
        let world = app.world_mut();
        let entity = signal_entity::<u32>(world);
        *world
            .entity_mut(entity)
            .get_mut::<Signal>()
            .unwrap()
            .get_mut::<u32>() = 2;
    }
    app.update();

    assert_eq!(label_texts(app.world_mut()), ["2"]);
}

context_key!(CLONE_VALUE, ReadSignalHandle<u32>);

fn clone_provider() -> impl View {
    view! {
        let value = signal(1u32);
        provide_context(&CLONE_VALUE, value.read());

        bsn! {
            #root
            Children [ >clone_leaf() ]
        }
    }
}

fn clone_leaf() -> impl View {
    view! {
        let value = use_context(&CLONE_VALUE);
        let first = memo(|ctx| *value.get(&ctx) + 1);
        let second = memo(|ctx| *value.get(&ctx) + 2);

        bsn! {
            #root
            Children [
                Label(bind(first))
                --
                Label(bind(second))
            ]
        }
    }
}

#[test]
fn use_context_result_can_be_cloned_into_multiple_closures() {
    let mut app = setup_app();
    spawn_view(app.world_mut(), clone_provider());
    app.update();

    let labels = label_texts(app.world_mut());
    assert_eq!(labels.len(), 2, "unexpected labels: {labels:?}");
    assert!(
        labels.contains(&"2".to_owned()),
        "unexpected labels: {labels:?}"
    );
    assert!(
        labels.contains(&"3".to_owned()),
        "unexpected labels: {labels:?}"
    );
}

context_key!(CONDITIONAL_VALUE, u32);

fn conditional_leaf() -> impl View {
    view! {
        let value = use_context(&CONDITIONAL_VALUE);
        let text = format!("{value}");

        bsn! {
            #root
            Label(text)
        }
    }
}

fn conditional_provider() -> impl View {
    view! {
        let show = signal(false);
        provide_context(&CONDITIONAL_VALUE, 5u32);

        bsn! {
            #root
            Children [
                if show {
                    >conditional_leaf()
                }
            ]
        }
    }
}

#[test]
fn conditionally_mounted_views_inherit_context() {
    let mut app = setup_app();
    spawn_view(app.world_mut(), conditional_provider());
    app.update();
    assert!(label_texts(app.world_mut()).is_empty());

    set_bool_signal(app.world_mut(), true);
    app.update();

    let labels = label_texts(app.world_mut());
    assert_eq!(labels, ["5"]);
}

#[derive(Clone, Debug, PartialEq)]
struct Row(u32);

context_key!(LIST_VALUE, u32);

fn list_leaf(row: ReadSignalHandle<Row>) -> impl View {
    view! {
        let value = use_context(&LIST_VALUE);
        let text = memo(|ctx| format!("{}:{value}", row.get(&ctx).0));

        bsn! {
            #root
            Label(bind(text))
        }
    }
}

fn list_provider() -> impl View {
    view! {
        let rows = signal(Vec::<Row>::new());
        provide_context(&LIST_VALUE, 9u32);

        bsn! {
            #root
            Children [
                for row in rows.keyed(|row| row.0) {
                    >list_leaf(row)
                }
            ]
        }
    }
}

#[test]
fn list_rows_mounted_later_inherit_context() {
    let mut app = setup_app();
    spawn_view(app.world_mut(), list_provider());
    app.update();
    assert!(label_texts(app.world_mut()).is_empty());

    {
        let world = app.world_mut();
        let entity = signal_entity::<Vec<Row>>(world);
        *world
            .entity_mut(entity)
            .get_mut::<Signal>()
            .unwrap()
            .get_mut::<Vec<Row>>() = vec![Row(3)];
    }
    app.update();
    app.update();

    let labels = label_texts(app.world_mut());
    assert_eq!(labels, ["3:9"]);
}

context_key!(SCENE_LIST_VALUE, u32);

fn scene_list_leaf() -> impl View {
    view! {
        let value = use_context(&SCENE_LIST_VALUE);
        let text = format!("{value}");

        bsn! {
            #root
            Label(text)
        }
    }
}

fn scene_list_provider() -> impl View {
    view! {
        provide_context(&SCENE_LIST_VALUE, 13u32);

        bsn_list! {
            #first
            Label("first")
            --
            #second
            Label("second")
            Children [ >scene_list_leaf() ]
        }
    }
}

#[test]
fn scene_list_children_inherit_context_from_the_hidden_owner() {
    let mut app = setup_app();
    spawn_view(app.world_mut(), scene_list_provider());

    let labels = label_texts(app.world_mut());
    assert!(
        labels.contains(&"first".to_owned()),
        "unexpected labels: {labels:?}"
    );
    assert!(
        labels.contains(&"second".to_owned()),
        "unexpected labels: {labels:?}"
    );
    assert!(
        labels.contains(&"13".to_owned()),
        "unexpected labels: {labels:?}"
    );
}
