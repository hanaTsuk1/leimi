use std::sync::{Arc, Mutex};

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
use leimi_view::{BindNode, NodeHandle, View, ViewDef, ViewInstance};

#[derive(Component, Default, Clone, Debug, PartialEq)]
struct Label(String);

fn setup_app() -> App {
    let mut app = App::new();
    app.add_plugins((
        TaskPoolPlugin::default(),
        AssetPlugin::default(),
        ScenePlugin,
        ReactivityPlugin,
    ));
    app
}

fn build_view(signal_handles: Option<Arc<Mutex<Vec<SignalHandle<u32>>>>>) -> ViewDef {
    ViewDef::new(move |builder| {
        let count = builder.signal(0u32);
        if let Some(handles) = &signal_handles {
            handles.lock().unwrap().push(count.clone());
        }
        let doubled = builder.memo(move |ctx| *count.get(&ctx) * 2);

        let text = NodeHandle::new();
        let text_for_effect = text.clone();
        let text_for_scene = text.clone();

        builder.effect(move |mut ctx| {
            let value = *doubled.get(&ctx);
            ctx.set_component::<Label>(text_for_effect.get_entity(), |label| {
                label.0 = format!("{value}");
            });
        });

        bsn! {
            #root
            Children [
                #text
                Label("init")
                BindNode(text_for_scene)
                --
                #other
                Label("other")
            ]
        }
    })
}

fn build_list_view(signal_handles: Option<Arc<Mutex<Vec<SignalHandle<u32>>>>>) -> ViewDef {
    ViewDef::new_scene_list(move |builder| {
        let count = builder.signal(0u32);
        if let Some(handles) = &signal_handles {
            handles.lock().unwrap().push(count.clone());
        }
        let doubled = builder.memo(move |ctx| *count.get(&ctx) * 2);

        let text = NodeHandle::new();
        let text_for_effect = text.clone();
        let text_for_scene = text.clone();

        builder.effect(move |mut ctx| {
            let value = *doubled.get(&ctx);
            ctx.set_component::<Label>(text_for_effect.get_entity(), |label| {
                label.0 = format!("{value}");
            });
        });

        bsn_list! {
            #first
            Label("first")
            BindNode(text_for_scene)
            --
            #second
            Label("second")
        }
    })
}

fn label_of(world: &mut World, root: Entity) -> String {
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

fn signal_entities(world: &mut World) -> Vec<Entity> {
    world
        .query_filtered::<Entity, (With<Signal>, Without<Memo>)>()
        .iter(world)
        .collect()
}

fn component_counts(world: &mut World) -> (usize, usize, usize) {
    (
        world
            .query_filtered::<&Signal, Without<Memo>>()
            .iter(world)
            .count(),
        world.query::<&Memo>().iter(world).count(),
        world.query::<&Effect>().iter(world).count(),
    )
}

#[test]
fn view_creates_state_only_when_spawned() {
    let mut app = setup_app();
    let view = build_view(None);

    {
        let world = app.world_mut();
        assert_eq!(component_counts(world), (0, 0, 0));

        let instance: ViewInstance = world.run_system_once(view.spawn()).unwrap();
        let root = instance.root().unwrap();
        assert_eq!(component_counts(world), (1, 1, 1));
        assert_eq!(label_of(world, root), "init");
    }

    app.update();

    {
        let world = app.world_mut();
        let roots = world
            .query::<(Entity, &Children)>()
            .iter(world)
            .map(|(entity, _)| entity)
            .collect::<Vec<_>>();
        assert_eq!(roots.len(), 1);
        assert_eq!(label_of(world, roots[0]), "0");

        let signal = signal_entities(world)[0];
        *world
            .entity_mut(signal)
            .get_mut::<Signal>()
            .unwrap()
            .get_mut::<u32>() = 5;
    }

    app.update();

    {
        let world = app.world_mut();
        let roots = world
            .query::<(Entity, &Children)>()
            .iter(world)
            .map(|(entity, _)| entity)
            .collect::<Vec<_>>();
        assert_eq!(label_of(world, roots[0]), "10");
    }
}

#[test]
fn each_spawn_has_independent_state_and_cleans_up() {
    let mut app = setup_app();
    let handles = Arc::new(Mutex::new(Vec::new()));
    let view = build_view(Some(handles.clone()));

    let (root_a, root_b) = {
        let world = app.world_mut();
        let instance_a: ViewInstance = world.run_system_once(view.spawn()).unwrap();
        let instance_b: ViewInstance = world.run_system_once(view.spawn()).unwrap();
        let root_a = instance_a.root().unwrap();
        let root_b = instance_b.root().unwrap();
        assert_eq!(component_counts(world), (2, 2, 2));
        (root_a, root_b)
    };
    assert_eq!(handles.lock().unwrap().len(), 2);

    app.update();
    {
        let world = app.world_mut();
        assert_eq!(label_of(world, root_a), "0");
        assert_eq!(label_of(world, root_b), "0");
    }

    {
        let world = app.world_mut();
        let first_signal = handles.lock().unwrap()[0].get_entity();
        *world
            .entity_mut(first_signal)
            .get_mut::<Signal>()
            .unwrap()
            .get_mut::<u32>() = 5;
    }

    app.update();
    {
        let world = app.world_mut();
        assert_eq!(label_of(world, root_a), "10");
        assert_eq!(label_of(world, root_b), "0");
    }

    {
        let world = app.world_mut();
        world.entity_mut(root_a).despawn();
        world.flush();
        assert_eq!(component_counts(world), (1, 1, 1));
    }

    {
        let world = app.world_mut();
        world.entity_mut(root_b).despawn();
        world.flush();
        assert_eq!(component_counts(world), (0, 0, 0));
    }
}

#[test]
fn scene_list_uses_hidden_owner_and_cleans_up() {
    let mut app = setup_app();
    let handles = Arc::new(Mutex::new(Vec::new()));
    let view = build_list_view(Some(handles.clone()));

    let (owner, root_a, root_b) = {
        let world = app.world_mut();
        let instance: ViewInstance = world.run_system_once(view.spawn()).unwrap();
        assert_eq!(instance.roots().len(), 2);
        assert_ne!(instance.owner(), instance.roots()[0]);
        assert_eq!(component_counts(world), (1, 1, 1));
        (instance.owner(), instance.roots()[0], instance.roots()[1])
    };

    app.update();
    {
        let world = app.world_mut();
        assert_eq!(world.entity(root_a).get::<Label>().unwrap().0, "0");
        assert_eq!(world.entity(root_b).get::<Label>().unwrap().0, "second");

        let signal = handles.lock().unwrap()[0].get_entity();
        *world
            .entity_mut(signal)
            .get_mut::<Signal>()
            .unwrap()
            .get_mut::<u32>() = 5;
    }

    app.update();
    {
        let world = app.world_mut();
        assert_eq!(world.entity(root_a).get::<Label>().unwrap().0, "10");
        assert_eq!(world.entity(root_b).get::<Label>().unwrap().0, "second");
    }

    {
        let world = app.world_mut();
        world.entity_mut(owner).despawn();
        world.flush();
        assert!(world.get_entity(root_a).is_err());
        assert!(world.get_entity(root_b).is_err());
        assert_eq!(component_counts(world), (0, 0, 0));
    }
}
