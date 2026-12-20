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
use leimi_reactivity::{Effect, Memo, ReactivityPlugin, Signal, SignalHandle, WorldReactivityExt};
use leimi_view::{View, ViewInstance, ViewPlugin, effect, memo, signal, view};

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

fn conditional_view() -> impl View {
    view! {
        let show = signal(true);
        let branch_value = memo(|ctx| *show.get(&ctx));
        effect(|ctx| {
            let _ = *branch_value.get(&ctx);
        });

        bsn! {
            #root
            Children [
                #keep
                Label("keep")
                --
                if show {
                    #branch
                    Label("branch")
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

fn user_signal_entity(world: &mut World) -> Entity {
    world
        .query_filtered::<Entity, (With<Signal>, Without<Memo>)>()
        .iter(world)
        .find(|&entity| {
            world
                .entity(entity)
                .get::<Signal>()
                .is_some_and(|signal| signal.try_get::<bool>().is_some())
        })
        .expect("user signal should exist")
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
fn conditional_branch_mounts_and_unmounts() {
    let mut app = setup_app();
    let root = {
        let world = app.world_mut();
        let instance: ViewInstance = world.run_system_once(conditional_view().spawn()).unwrap();
        instance.root().unwrap()
    };

    app.update();
    {
        let world = app.world_mut();
        // user signal, generated condition memo, user memo, user effect
        assert_eq!(reactivity_counts(world), (1, 2, 1));
        assert_eq!(root_labels(world, root), ["keep", "branch", "tail"]);
    }

    {
        let world = app.world_mut();
        let signal = user_signal_entity(world);
        world
            .entity_mut(signal)
            .get_mut::<Signal>()
            .unwrap()
            .get_mut::<bool>()
            .clone_from(&false);
    }
    app.update();
    {
        let world = app.world_mut();
        assert_eq!(root_labels(world, root), ["keep", "tail"]);
    }

    {
        let world = app.world_mut();
        let signal = user_signal_entity(world);
        world
            .entity_mut(signal)
            .get_mut::<Signal>()
            .unwrap()
            .get_mut::<bool>()
            .clone_from(&true);
    }
    app.update();
    {
        let world = app.world_mut();
        assert_eq!(root_labels(world, root), ["keep", "branch", "tail"]);
        world.entity_mut(root).despawn();
        world.flush();
        assert_eq!(reactivity_counts(world), (0, 0, 0));
    }
}

fn if_else_view() -> impl View {
    view! {
        let show = signal(true);

        bsn! {
            #root
            Children [
                #first
                Label("first")
                --
                if show {
                    Label("then")
                } else {
                    Label("else")
                }
                --
                #last
                Label("last")
            ]
        }
    }
}

#[test]
fn conditional_supports_else_and_preserves_siblings() {
    let mut app = setup_app();
    let root = {
        let world = app.world_mut();
        let instance: ViewInstance = world.run_system_once(if_else_view().spawn()).unwrap();
        instance.root().unwrap()
    };

    app.update();
    {
        let world = app.world_mut();
        assert_eq!(root_labels(world, root), ["first", "then", "last"]);
        let signal = user_signal_entity(world);
        world
            .entity_mut(signal)
            .get_mut::<Signal>()
            .unwrap()
            .get_mut::<bool>()
            .clone_from(&false);
    }

    app.update();
    {
        let world = app.world_mut();
        assert_eq!(root_labels(world, root), ["first", "else", "last"]);
    }
}

fn u32_signal_entity(world: &mut World) -> Entity {
    let mut entities = world
        .query_filtered::<Entity, (With<Signal>, Without<Memo>)>()
        .iter(world)
        .filter(|&entity| {
            world
                .entity(entity)
                .get::<Signal>()
                .is_some_and(|signal| signal.try_get::<u32>().is_some())
        })
        .collect::<Vec<_>>();
    assert_eq!(entities.len(), 1, "expected exactly one u32 signal");
    entities.pop().unwrap()
}

fn bool_signal_entities(world: &mut World) -> Vec<Entity> {
    let mut entities = world
        .query_filtered::<Entity, (With<Signal>, Without<Memo>)>()
        .iter(world)
        .filter(|&entity| {
            world
                .entity(entity)
                .get::<Signal>()
                .is_some_and(|signal| signal.try_get::<bool>().is_some())
        })
        .collect::<Vec<_>>();
    entities.sort();
    entities
}

fn stateful_child() -> impl View {
    view! {
        let value = signal(0u32);
        let doubled = memo(|ctx| *value.get(&ctx) * 2);
        effect(|ctx| {
            let _ = *doubled.get(&ctx);
        });

        bsn! {
            Label("child")
        }
    }
}

fn stateful_conditional_view() -> impl View {
    view! {
        let show = signal(true);

        bsn! {
            #root
            Children [
                if show {
                    #branch
                    Label("branch")
                    Children [
                        #child_slot
                        >stateful_child()
                    ]
                }
                --
                #tail
                Label("tail")
            ]
        }
    }
}

#[test]
fn conditional_unmounts_child_state_and_remounts_fresh() {
    let mut app = setup_app();
    let root = {
        let world = app.world_mut();
        let instance: ViewInstance = world
            .run_system_once(stateful_conditional_view().spawn())
            .unwrap();
        instance.root().unwrap()
    };

    app.update();
    {
        let world = app.world_mut();
        assert_eq!(root_labels(world, root), ["branch", "tail"]);
        // bool signal + u32 child signal, condition memo + child memo, child effect
        assert_eq!(reactivity_counts(world), (2, 2, 1));
    }

    {
        let world = app.world_mut();
        let signal = user_signal_entity(world);
        world
            .entity_mut(signal)
            .get_mut::<Signal>()
            .unwrap()
            .get_mut::<bool>()
            .clone_from(&false);
    }
    app.update();
    {
        let world = app.world_mut();
        assert_eq!(root_labels(world, root), ["tail"]);
        // branch child's signal/memo/effect must be gone
        assert_eq!(reactivity_counts(world), (1, 1, 0));
    }

    {
        let world = app.world_mut();
        let signal = user_signal_entity(world);
        world
            .entity_mut(signal)
            .get_mut::<Signal>()
            .unwrap()
            .get_mut::<bool>()
            .clone_from(&true);
    }
    app.update();
    {
        let world = app.world_mut();
        assert_eq!(root_labels(world, root), ["branch", "tail"]);
        assert_eq!(reactivity_counts(world), (2, 2, 1));
    }
}

fn nested_conditional_view() -> impl View {
    view! {
        let outer_count = signal(1u32);
        let outer = memo(|ctx| *outer_count.get(&ctx) > 0);
        let inner = signal(true);

        bsn! {
            #root
            Children [
                if outer {
                    #outer_node
                    Label("outer")
                    Children [
                        if inner {
                            Label("inner")
                        }
                    ]
                }
                --
                #tail
                Label("tail")
            ]
        }
    }
}

#[test]
fn nested_conditionals_are_owned_by_their_branch() {
    let mut app = setup_app();
    let root = {
        let world = app.world_mut();
        let instance: ViewInstance = world
            .run_system_once(nested_conditional_view().spawn())
            .unwrap();
        instance.root().unwrap()
    };

    app.update();
    {
        let world = app.world_mut();
        assert_eq!(root_labels(world, root), ["outer", "tail"]);
        // two user signals, outer memo + two condition memos
        assert_eq!(reactivity_counts(world), (2, 3, 0));
        assert_eq!(bool_signal_entities(world).len(), 1);
    }

    {
        let world = app.world_mut();
        let outer = u32_signal_entity(world);
        world
            .entity_mut(outer)
            .get_mut::<Signal>()
            .unwrap()
            .get_mut::<u32>()
            .clone_from(&0);
    }
    app.update();
    {
        let world = app.world_mut();
        assert_eq!(root_labels(world, root), ["tail"]);
        // inner condition memo was owned by the outer branch
        assert_eq!(reactivity_counts(world), (2, 2, 0));
    }

    {
        let world = app.world_mut();
        let outer = u32_signal_entity(world);
        world
            .entity_mut(outer)
            .get_mut::<Signal>()
            .unwrap()
            .get_mut::<u32>()
            .clone_from(&1);
    }
    app.update();
    {
        let world = app.world_mut();
        assert_eq!(root_labels(world, root), ["outer", "tail"]);
        assert_eq!(reactivity_counts(world), (2, 3, 0));
    }
}

fn closure_condition_view() -> impl View {
    view! {
        let count = signal(0u32);

        bsn! {
            #root
            Children [
                if |ctx| *count.get(ctx) > 0 {
                    Label("positive")
                }
                --
                #tail
                Label("tail")
            ]
        }
    }
}

#[test]
fn conditional_accepts_reactive_closure() {
    let mut app = setup_app();
    let root = {
        let world = app.world_mut();
        let instance: ViewInstance = world
            .run_system_once(closure_condition_view().spawn())
            .unwrap();
        instance.root().unwrap()
    };

    app.update();
    {
        let world = app.world_mut();
        assert_eq!(root_labels(world, root), ["tail"]);
        let signal = u32_signal_entity(world);
        world
            .entity_mut(signal)
            .get_mut::<Signal>()
            .unwrap()
            .get_mut::<u32>()
            .clone_from(&1);
    }
    app.update();
    {
        let world = app.world_mut();
        assert_eq!(root_labels(world, root), ["positive", "tail"]);
    }
}

fn else_if_view() -> impl View {
    view! {
        let mode = signal(0u32);
        let first = memo(|ctx| *mode.get(&ctx) == 1);
        let second = memo(|ctx| *mode.get(&ctx) == 2);

        bsn! {
            #root
            Children [
                if first {
                    Label("first")
                } else if second {
                    Label("second")
                } else {
                    Label("else")
                }
            ]
        }
    }
}

#[test]
fn conditional_else_if_switches_branches() {
    let mut app = setup_app();
    let root = {
        let world = app.world_mut();
        let instance: ViewInstance = world.run_system_once(else_if_view().spawn()).unwrap();
        instance.root().unwrap()
    };

    app.update();
    assert_eq!(root_labels(app.world_mut(), root), ["else"]);

    {
        let world = app.world_mut();
        let signal = u32_signal_entity(world);
        world
            .entity_mut(signal)
            .get_mut::<Signal>()
            .unwrap()
            .get_mut::<u32>()
            .clone_from(&2);
    }
    app.update();
    assert_eq!(root_labels(app.world_mut(), root), ["second"]);

    {
        let world = app.world_mut();
        let signal = u32_signal_entity(world);
        world
            .entity_mut(signal)
            .get_mut::<Signal>()
            .unwrap()
            .get_mut::<u32>()
            .clone_from(&1);
    }
    app.update();
    assert_eq!(root_labels(app.world_mut(), root), ["first"]);
}

fn only_child_view() -> impl View {
    view! {
        bsn! {
            Label("only")
        }
    }
}

fn conditional_child_marker_view() -> impl View {
    view! {
        let show = signal(true);

        bsn! {
            #root
            Children [
                if show {
                    >only_child_view()
                }
                --
                #tail
                Label("tail")
            ]
        }
    }
}

#[test]
fn conditional_branch_can_be_only_a_child_view() {
    let mut app = setup_app();
    let root = {
        let world = app.world_mut();
        let instance: ViewInstance = world
            .run_system_once(conditional_child_marker_view().spawn())
            .unwrap();
        instance.root().unwrap()
    };

    app.update();
    {
        let world = app.world_mut();
        assert_eq!(root_labels(world, root), ["only", "tail"]);
        assert_eq!(world.entity(root).get::<Children>().unwrap().len(), 2);
    }

    {
        let world = app.world_mut();
        let signal = user_signal_entity(world);
        world
            .entity_mut(signal)
            .get_mut::<Signal>()
            .unwrap()
            .get_mut::<bool>()
            .clone_from(&false);
    }
    app.update();
    {
        let world = app.world_mut();
        assert_eq!(root_labels(world, root), ["tail"]);
        assert_eq!(world.entity(root).get::<Children>().unwrap().len(), 1);
    }
}

fn top_level_conditional_view() -> impl View {
    view! {
        let show = signal(true);

        bsn_list! {
            #keep
            Label("keep")
            --
            if show {
                Label("branch")
            }
            --
            #tail
            Label("tail")
        }
    }
}

fn all_labels(world: &mut World) -> Vec<String> {
    let mut labels = world
        .query::<&Label>()
        .iter(world)
        .map(|label| label.0.clone())
        .collect::<Vec<_>>();
    labels.sort();
    labels
}

#[test]
fn conditional_at_scene_list_root_mounts_and_cleans_up() {
    let mut app = setup_app();
    let owner = {
        let world = app.world_mut();
        let instance: ViewInstance = world
            .run_system_once(top_level_conditional_view().spawn())
            .unwrap();
        instance.owner()
    };

    app.update();
    assert_eq!(all_labels(app.world_mut()), ["branch", "keep", "tail"]);

    {
        let world = app.world_mut();
        let signal = user_signal_entity(world);
        world
            .entity_mut(signal)
            .get_mut::<Signal>()
            .unwrap()
            .get_mut::<bool>()
            .clone_from(&false);
    }
    app.update();
    assert_eq!(all_labels(app.world_mut()), ["keep", "tail"]);

    {
        let world = app.world_mut();
        let signal = user_signal_entity(world);
        world
            .entity_mut(signal)
            .get_mut::<Signal>()
            .unwrap()
            .get_mut::<bool>()
            .clone_from(&true);
    }
    app.update();
    assert_eq!(all_labels(app.world_mut()), ["branch", "keep", "tail"]);

    {
        let world = app.world_mut();
        world.entity_mut(owner).despawn();
        world.flush();
        assert_eq!(all_labels(world).len(), 0);
        assert_eq!(reactivity_counts(world), (0, 0, 0));
    }
}

fn named_leaf(name: String) -> impl View {
    view! {
        bsn! {
            Label({name})
        }
    }
}

fn branch_capturing_argument(name: String) -> impl View {
    view! {
        let show = signal(true);

        bsn! {
            #root
            Children [
                if show {
                    >named_leaf(name)
                }
                --
                #tail
                Label("tail")
            ]
        }
    }
}

#[test]
fn conditional_branch_captures_outer_view_arguments() {
    let mut app = setup_app();
    let root = {
        let world = app.world_mut();
        let instance: ViewInstance = world
            .run_system_once(branch_capturing_argument("leaf".to_string()).spawn())
            .unwrap();
        instance.root().unwrap()
    };

    app.update();
    assert_eq!(root_labels(app.world_mut(), root), ["leaf", "tail"]);
}

fn branch_with_outer_component_argument(name: String) -> impl View {
    view! {
        let show = signal(true);

        bsn! {
            #root
            Children [
                if show {
                    Label({name})
                }
                --
                #tail
                Label("tail")
            ]
        }
    }
}

#[test]
fn conditional_branch_captures_outer_component_argument() {
    let mut app = setup_app();
    let root = {
        let world = app.world_mut();
        let instance: ViewInstance = world
            .run_system_once(branch_with_outer_component_argument("component".to_string()).spawn())
            .unwrap();
        instance.root().unwrap()
    };

    app.update();
    assert_eq!(root_labels(app.world_mut(), root), ["component", "tail"]);
}

fn branch_with_outer_format_argument(name: String) -> impl View {
    view! {
        let show = signal(true);

        bsn! {
            #root
            Children [
                if show {
                    Label({format!("value: {}", name)})
                }
                --
                #tail
                Label("tail")
            ]
        }
    }
}

#[test]
fn conditional_branch_captures_outer_argument_inside_macro() {
    let mut app = setup_app();
    let root = {
        let world = app.world_mut();
        let instance: ViewInstance = world
            .run_system_once(branch_with_outer_format_argument("macro".to_string()).spawn())
            .unwrap();
        instance.root().unwrap()
    };

    app.update();
    assert_eq!(root_labels(app.world_mut(), root), ["value: macro", "tail"]);
}

fn conditional_with_outer_flag(flag: SignalHandle<bool>) -> impl View {
    view! {
        bsn! {
            #root
            Children [
                if flag {
                    Label("on")
                } else {
                    Label("off")
                }
            ]
        }
    }
}

#[test]
fn conditional_condition_accepts_outer_signal_handle() {
    let mut app = setup_app();
    let (root, signal) = {
        let world = app.world_mut();
        let owner = world.spawn_owner().id();
        let signal = world.spawn_signal(true, owner).id();
        let handle = SignalHandle::from_entity(signal);
        let instance: ViewInstance = world
            .run_system_once(conditional_with_outer_flag(handle).spawn())
            .unwrap();
        (instance.root().unwrap(), signal)
    };

    app.update();
    assert_eq!(root_labels(app.world_mut(), root), ["on"]);

    {
        let world = app.world_mut();
        world
            .entity_mut(signal)
            .get_mut::<Signal>()
            .unwrap()
            .get_mut::<bool>()
            .clone_from(&false);
    }
    app.update();
    assert_eq!(root_labels(app.world_mut(), root), ["off"]);
}
