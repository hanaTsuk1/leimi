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
use leimi_reactivity::{Effect, Memo, ReactivityPlugin, Signal, SignalHandle};
use leimi_view::{View, ViewInstance, ViewPlugin, bind, effect, memo, signal, view};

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

fn child_view(parent_count: SignalHandle<u32>) -> impl View {
    view! {
        let doubled = memo(|ctx| *parent_count.get(&ctx) * 2);
        let text = memo(|ctx| format!("{}:{}", parent_count.get(&ctx), doubled.get(&ctx)));

        bsn! {
            #root
            Label(bind(text))
        }
    }
}

fn parent_view() -> impl View {
    view! {
        let count = signal(0u32);
        let text = memo(|ctx| format!("parent{}", count.get(&ctx)));

        bsn! {
            #root
            Label(bind(text))
            Children [
                #slot
                Label("slot")
                >child_view(count)
            ]
        }
    }
}

fn list_child() -> impl View {
    view! {
        let list_count = signal(0u32);

        effect(|ctx| {
            let _ = *list_count.get(&ctx);
        });

        bsn_list! {
            #one
            Label("one")
            --
            #two
            Label("two")
        }
    }
}

fn list_parent() -> impl View {
    view! {
        bsn! {
            #root
            Label("root")
            Children [
                #slot
                Label("slot")
                >list_child()
                --
                #tail
                Label("tail")
            ]
        }
    }
}

fn grandchild_view(parent_count: SignalHandle<u32>) -> impl View {
    view! {
        let text = memo(|ctx| format!("grand{}", parent_count.get(&ctx)));

        bsn! {
            #root
            Label(bind(text))
        }
    }
}

fn middle_view(parent_count: SignalHandle<u32>) -> impl View {
    view! {
        bsn! {
            #root
            Label("middle")
            Children [
                #inner
                Label("inner")
                >grandchild_view(parent_count)
            ]
        }
    }
}

fn top_view() -> impl View {
    view! {
        let count = signal(7u32);

        bsn! {
            #root
            Children [
                #slot
                Label("slot")
                >middle_view(count)
            ]
        }
    }
}

fn count_entities(world: &mut World) -> (usize, usize, usize) {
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
fn child_view_receives_parent_signal() {
    let mut app = setup_app();
    let root = {
        let world = app.world_mut();
        let instance: ViewInstance = world.run_system_once(parent_view().spawn()).unwrap();
        let root = instance.root().unwrap();
        assert_eq!(count_entities(world), (1, 3, 2));
        root
    };

    app.update();
    {
        let world = app.world_mut();
        assert_eq!(world.entity(root).get::<Label>().unwrap().0, "parent0");
        let slot = world.entity(root).get::<Children>().unwrap()[0];
        assert_eq!(world.entity(slot).get::<Label>().unwrap().0, "0:0");

        let signal = world
            .query_filtered::<Entity, (With<Signal>, Without<Memo>)>()
            .iter(world)
            .next()
            .unwrap();
        *world
            .entity_mut(signal)
            .get_mut::<Signal>()
            .unwrap()
            .get_mut::<u32>() = 5;
    }

    app.update();
    {
        let world = app.world_mut();
        assert_eq!(world.entity(root).get::<Label>().unwrap().0, "parent5");
        let slot = world.entity(root).get::<Children>().unwrap()[0];
        assert_eq!(world.entity(slot).get::<Label>().unwrap().0, "5:10");

        world.entity_mut(root).despawn();
        world.flush();
        assert_eq!(count_entities(world), (0, 0, 0));
    }
}

#[test]
fn scene_list_child_roots_become_siblings_of_owner() {
    let mut app = setup_app();
    let (root, slot, one, two) = {
        let world = app.world_mut();
        let instance: ViewInstance = world.run_system_once(list_parent().spawn()).unwrap();
        let root = instance.root().unwrap();
        let slot = world.entity(root).get::<Children>().unwrap()[0];
        assert_eq!(count_entities(world), (1, 0, 1));

        let children = world.entity(root).get::<Children>().unwrap().to_vec();
        assert_eq!(children.len(), 4);
        assert_eq!(children[0], slot);
        let one = children[1];
        let two = children[2];
        assert_eq!(world.entity(children[3]).get::<Label>().unwrap().0, "tail");
        assert_eq!(world.entity(one).get::<Label>().unwrap().0, "one");
        assert_eq!(world.entity(two).get::<Label>().unwrap().0, "two");
        (root, slot, one, two)
    };

    app.update();
    assert_eq!(count_entities(app.world_mut()), (1, 0, 1));

    {
        let world = app.world_mut();
        world.entity_mut(root).despawn();
        world.flush();
        assert!(world.get_entity(slot).is_err());
        assert!(world.get_entity(one).is_err());
        assert!(world.get_entity(two).is_err());
        assert_eq!(count_entities(world), (0, 0, 0));
    }
}

#[test]
fn child_views_can_nest_recursively() {
    let mut app = setup_app();
    let (root, inner) = {
        let world = app.world_mut();
        let instance: ViewInstance = world.run_system_once(top_view().spawn()).unwrap();
        let root = instance.root().unwrap();
        let slot = world.entity(root).get::<Children>().unwrap()[0];
        let inner = world.entity(slot).get::<Children>().unwrap()[0];
        assert_eq!(count_entities(world), (1, 1, 1));
        (root, inner)
    };

    app.update();
    {
        let world = app.world_mut();
        assert_eq!(world.entity(inner).get::<Label>().unwrap().0, "grand7");

        let signal = world
            .query_filtered::<Entity, (With<Signal>, Without<Memo>)>()
            .iter(world)
            .next()
            .unwrap();
        *world
            .entity_mut(signal)
            .get_mut::<Signal>()
            .unwrap()
            .get_mut::<u32>() = 9;
    }

    app.update();
    {
        let world = app.world_mut();
        assert_eq!(world.entity(inner).get::<Label>().unwrap().0, "grand9");

        world.entity_mut(root).despawn();
        world.flush();
        assert_eq!(count_entities(world), (0, 0, 0));
    }
}
