use bevy_app::{App, TaskPoolPlugin};
use bevy_asset::AssetPlugin;
use bevy_ecs::{
    component::Component,
    entity::Entity,
    event::EntityEvent,
    hierarchy::Children,
    observer::On,
    query::Without,
    system::{Query, RunSystemOnce},
    world::World,
};
use bevy_scene::{ScenePlugin, bsn, bsn_list, on};
use leimi_reactivity::{Effect, Memo, ReactivityPlugin, Signal};
use leimi_view::{BindNode, View, ViewInstance, ViewPlugin, effect, memo, signal, view};

#[derive(Component, Default, Clone, Debug, PartialEq)]
struct Label(String);

#[derive(EntityEvent)]
struct Bump {
    entity: Entity,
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

fn counter_view() -> impl View {
    view! {
        let count = signal(0u32);
        let doubled = memo(|ctx| *count.get(&ctx) * 2);

        effect(|mut ctx| {
            let value = *doubled.get(&ctx);
            ctx.set_component::<Label>(text.get_entity(), |label| {
                label.0 = format!("{value}");
            });
        });

        bsn! {
            #root
            Children [
                #text
                Label("init")
                --
                #other
                Label("other")
                on(|_: On<Bump>, mut signals: Query<&mut Signal>| {
                    let mut signal = signals.get_mut(count.get_entity()).unwrap();
                    *signal.get_mut::<u32>() += 1;
                })
            ]
        }
    }
}

fn list_view() -> impl View {
    view! {
        let count = signal(0u32);

        effect(|mut ctx| {
            let value = *count.get(&ctx);
            ctx.set_component::<Label>(first.get_entity(), |label| {
                label.0 = format!("{value}");
            });
        });

        bsn_list! {
            #first
            Label("first")
            --
            #second
            Label("second")
        }
    }
}

fn label_of_bound_child(world: &mut World, root: Entity) -> String {
    let children = world
        .entity(root)
        .get::<Children>()
        .expect("view root should have children")
        .to_vec();
    let text = children
        .into_iter()
        .find(|child| world.entity(*child).contains::<BindNode>())
        .expect("text child should be bound");
    world.entity(text).get::<Label>().unwrap().0.clone()
}

fn entity_with_label(world: &mut World, root: Entity, expected: &str) -> Entity {
    let children = world
        .entity(root)
        .get::<Children>()
        .expect("view root should have children")
        .to_vec();
    children
        .into_iter()
        .find(|child| {
            world
                .entity(*child)
                .get::<Label>()
                .is_some_and(|label| label.0 == expected)
        })
        .expect("child with label should exist")
}

fn count_entities(world: &mut World) -> (usize, usize, usize) {
    (
        world
            .query_filtered::<Entity, (bevy_ecs::query::With<Signal>, Without<Memo>)>()
            .iter(world)
            .count(),
        world.query::<&Memo>().iter(world).count(),
        world.query::<&Effect>().iter(world).count(),
    )
}

#[test]
fn view_macro_auto_binds_named_nodes() {
    let mut app = setup_app();
    let root = {
        let world = app.world_mut();
        let instance: ViewInstance = world.run_system_once(counter_view().spawn()).unwrap();
        let root = instance.root().unwrap();
        assert_eq!(count_entities(world), (1, 1, 1));
        assert_eq!(world.entity(root).get::<Label>(), None);
        root
    };

    app.update();
    {
        let world = app.world_mut();
        assert_eq!(label_of_bound_child(world, root), "0");

        let other = entity_with_label(world, root, "other");
        world.trigger(Bump { entity: other });
    }

    app.update();
    {
        let world = app.world_mut();
        assert_eq!(label_of_bound_child(world, root), "2");

        let signal = world
            .query_filtered::<Entity, (bevy_ecs::query::With<Signal>, Without<Memo>)>()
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
        assert_eq!(label_of_bound_child(world, root), "10");
    }
}

#[test]
fn view_macro_supports_scene_lists() {
    let mut app = setup_app();
    let (owner, first, second) = {
        let world = app.world_mut();
        let instance: ViewInstance = world.run_system_once(list_view().spawn()).unwrap();
        assert_eq!(instance.roots().len(), 2);
        assert_ne!(instance.owner(), instance.roots()[0]);
        (instance.owner(), instance.roots()[0], instance.roots()[1])
    };

    app.update();
    {
        let world = app.world_mut();
        assert_eq!(world.entity(first).get::<Label>().unwrap().0, "0");
        assert_eq!(world.entity(second).get::<Label>().unwrap().0, "second");

        let signal = world
            .query_filtered::<Entity, (bevy_ecs::query::With<Signal>, Without<Memo>)>()
            .iter(world)
            .next()
            .unwrap();
        *world
            .entity_mut(signal)
            .get_mut::<Signal>()
            .unwrap()
            .get_mut::<u32>() = 7;
    }

    app.update();
    {
        let world = app.world_mut();
        assert_eq!(world.entity(first).get::<Label>().unwrap().0, "7");
        assert_eq!(world.entity(second).get::<Label>().unwrap().0, "second");

        world.entity_mut(owner).despawn();
        world.flush();
        assert!(world.get_entity(first).is_err());
        assert!(world.get_entity(second).is_err());
        assert_eq!(count_entities(world), (0, 0, 0));
    }
}
