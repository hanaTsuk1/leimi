use bevy_app::{App, TaskPoolPlugin};
use bevy_asset::AssetPlugin;
use bevy_ecs::{
    component::Component,
    entity::Entity,
    query::{With, Without},
    system::RunSystemOnce,
    world::World,
};
use bevy_scene::{ScenePlugin, bsn};
use leimi_reactivity::{Memo, ReactivityPlugin, Signal, SignalHandle};
use leimi_view::{View, ViewInstance, ViewPlugin, bind, signal, view};

#[derive(Component, Default, Clone, Debug, PartialEq)]
struct Badge {
    value: u32,
    other: u32,
}

#[derive(Component, Clone, Default, Debug, PartialEq)]
struct Extra;

#[derive(Component, Clone, Default, Debug, PartialEq)]
struct Other {
    value: u32,
}

#[derive(Component, Clone, Default)]
struct Dependency;

#[derive(Component, Clone, Default)]
#[require(Dependency)]
struct RequiresDependency;

#[derive(Component, Clone, Default)]
#[require(Dependency)]
struct OtherRequiresDependency;

#[derive(Component, Clone, Default)]
struct RequiredByOther;

#[derive(Component, Clone, Default)]
#[require(RequiredByOther)]
struct RequiresOther;

#[derive(Component, Clone)]
#[relationship(relationship_target = TestChildren)]
struct TestParent(Entity);

impl Default for TestParent {
    fn default() -> Self {
        Self(Entity::PLACEHOLDER)
    }
}

#[derive(Component, Clone, Default)]
#[relationship_target(relationship = TestParent)]
struct TestChildren(Vec<Entity>);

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

fn settle(app: &mut App) {
    app.update();
    app.update();
}

fn conditional_badge() -> impl View {
    view! {
        let show = signal(true);
        let value = signal(0u32);

        bsn! {
            #root
            if show {
                Badge {
                    value: bind(value),
                    other: 7,
                }
            }
        }
    }
}

fn user_signal<T: 'static>(world: &mut World) -> SignalHandle<T> {
    let entity = world
        .query_filtered::<Entity, (With<Signal>, Without<Memo>)>()
        .iter(world)
        .find(|&entity| {
            world
                .entity(entity)
                .get::<Signal>()
                .is_some_and(|signal| signal.try_get::<T>().is_some())
        })
        .expect("signal should exist");
    SignalHandle::from_entity(entity)
}

fn set<T: 'static>(world: &mut World, handle: &SignalHandle<T>, value: T) {
    *world
        .entity_mut(handle.get_entity())
        .get_mut::<Signal>()
        .expect("signal entity should be alive")
        .get_mut::<T>() = value;
}

fn root(app: &mut App) -> Entity {
    let world = app.world_mut();
    let instance: ViewInstance = world.run_system_once(conditional_badge().spawn()).unwrap();
    instance.root().unwrap()
}

#[test]
fn conditional_component_tracks_condition_and_bound_fields() {
    let mut app = setup_app();
    let root = root(&mut app);
    settle(&mut app);

    {
        let world = app.world_mut();
        let badge = world
            .entity(root)
            .get::<Badge>()
            .expect("badge should exist");
        assert_eq!(badge, &Badge { value: 0, other: 7 });
    }

    {
        let world = app.world_mut();
        let value = user_signal::<u32>(world);
        set(world, &value, 5);
    }
    settle(&mut app);
    {
        let world = app.world_mut();
        let badge = world
            .entity(root)
            .get::<Badge>()
            .expect("badge should exist");
        assert_eq!(badge, &Badge { value: 5, other: 7 });
    }

    {
        let world = app.world_mut();
        let show = user_signal::<bool>(world);
        set(world, &show, false);
    }
    settle(&mut app);
    assert!(app.world().entity(root).get::<Badge>().is_none());

    {
        let world = app.world_mut();
        let value = user_signal::<u32>(world);
        set(world, &value, 9);
    }
    settle(&mut app);
    assert!(app.world().entity(root).get::<Badge>().is_none());

    {
        let world = app.world_mut();
        let show = user_signal::<bool>(world);
        set(world, &show, true);
    }
    settle(&mut app);
    {
        let world = app.world_mut();
        let badge = world
            .entity(root)
            .get::<Badge>()
            .expect("badge should exist");
        assert_eq!(badge, &Badge { value: 9, other: 7 });
    }
}

fn single_badge_binding() -> impl View {
    view! {
        let show = signal(true);

        bsn! {
            #root
            if show {
                Badge {
                    other: 1,
                }
            }
        }
    }
}

fn branch_components() -> impl View {
    view! {
        let mode = signal(0u8);
        let value = signal(4u32);

        bsn! {
            #root
            if |ctx| *mode.get(ctx) == 0 {
                Badge {
                    value: bind(value),
                    other: 1,
                }
                Extra
            } else if |ctx| *mode.get(ctx) == 1 {
                Other {
                    value: bind(value),
                }
            } else {
                Badge {
                    value: bind(value),
                    other: 2,
                }
            }
        }
    }
}

#[test]
fn conditional_component_branches_mount_and_replace_components() {
    let mut app = setup_app();
    let root = {
        let world = app.world_mut();
        let instance: ViewInstance = world.run_system_once(branch_components().spawn()).unwrap();
        instance.root().unwrap()
    };
    settle(&mut app);
    {
        let world = app.world_mut();
        assert_eq!(
            world.entity(root).get::<Badge>(),
            Some(&Badge { value: 4, other: 1 })
        );
        assert!(world.entity(root).contains::<Extra>());
        assert!(world.entity(root).get::<Other>().is_none());
    }

    {
        let world = app.world_mut();
        let value = user_signal::<u32>(world);
        set(world, &value, 5);
    }
    settle(&mut app);
    assert_eq!(
        app.world().entity(root).get::<Badge>(),
        Some(&Badge { value: 5, other: 1 })
    );

    {
        let world = app.world_mut();
        let mode = user_signal::<u8>(world);
        set(world, &mode, 1);
    }
    settle(&mut app);
    {
        let world = app.world_mut();
        assert!(world.entity(root).get::<Badge>().is_none());
        assert!(world.entity(root).get::<Extra>().is_none());
        assert_eq!(world.entity(root).get::<Other>(), Some(&Other { value: 5 }));
    }

    {
        let world = app.world_mut();
        let mode = user_signal::<u8>(world);
        set(world, &mode, 2);
    }
    settle(&mut app);
    {
        let world = app.world_mut();
        assert_eq!(
            world.entity(root).get::<Badge>(),
            Some(&Badge { value: 5, other: 2 })
        );
        assert!(world.entity(root).get::<Extra>().is_none());
        assert!(world.entity(root).get::<Other>().is_none());
    }

    {
        let world = app.world_mut();
        let mode = user_signal::<u8>(world);
        set(world, &mode, 0);
    }
    settle(&mut app);
    {
        let world = app.world_mut();
        assert_eq!(
            world.entity(root).get::<Badge>(),
            Some(&Badge { value: 5, other: 1 })
        );
        assert!(world.entity(root).contains::<Extra>());
        assert!(world.entity(root).get::<Other>().is_none());
    }
}

#[test]
#[should_panic(expected = "bound more than once")]
fn duplicate_component_binding_across_view_expansions_is_rejected() {
    let mut app = setup_app();
    {
        let world = app.world_mut();
        let first = single_badge_binding();
        let instance: ViewInstance = world.run_system_once(first.spawn()).unwrap();
        let root = instance.root().unwrap();
        let second = single_badge_binding();
        second.spawn_into(world, root).unwrap();
    }
    app.update();
}

fn required_component_binding() -> impl View {
    view! {
        let show = signal(true);

        bsn! {
            #root
            if show {
                RequiresDependency
            }
        }
    }
}

fn preexisting_required_component_binding() -> impl View {
    view! {
        let show = signal(true);

        bsn! {
            #root
            Dependency
            if show {
                RequiresDependency
            }
        }
    }
}

#[test]
fn conditional_component_required_components_respect_ownership() {
    let mut owned_app = setup_app();
    let owned_root = {
        let world = owned_app.world_mut();
        let instance: ViewInstance = world
            .run_system_once(required_component_binding().spawn())
            .unwrap();
        instance.root().unwrap()
    };
    settle(&mut owned_app);
    assert!(
        owned_app
            .world()
            .entity(owned_root)
            .contains::<RequiresDependency>()
    );
    assert!(
        owned_app
            .world()
            .entity(owned_root)
            .contains::<Dependency>()
    );
    {
        let world = owned_app.world_mut();
        let show = user_signal::<bool>(world);
        set(world, &show, false);
    }
    settle(&mut owned_app);
    assert!(
        !owned_app
            .world()
            .entity(owned_root)
            .contains::<RequiresDependency>()
    );
    assert!(
        !owned_app
            .world()
            .entity(owned_root)
            .contains::<Dependency>()
    );

    let mut preexisting_app = setup_app();
    let preexisting_root = {
        let world = preexisting_app.world_mut();
        let instance: ViewInstance = world
            .run_system_once(preexisting_required_component_binding().spawn())
            .unwrap();
        instance.root().unwrap()
    };
    settle(&mut preexisting_app);
    {
        let world = preexisting_app.world_mut();
        let show = user_signal::<bool>(world);
        set(world, &show, false);
    }
    settle(&mut preexisting_app);
    assert!(
        !preexisting_app
            .world()
            .entity(preexisting_root)
            .contains::<RequiresDependency>()
    );
    assert!(
        preexisting_app
            .world()
            .entity(preexisting_root)
            .contains::<Dependency>()
    );
}

#[test]
fn conditional_component_keeps_required_components_used_by_other_components() {
    let mut app = setup_app();
    let root = {
        let world = app.world_mut();
        let instance: ViewInstance = world
            .run_system_once(required_component_binding().spawn())
            .unwrap();
        instance.root().unwrap()
    };
    settle(&mut app);
    app.world_mut()
        .entity_mut(root)
        .insert(OtherRequiresDependency);

    {
        let world = app.world_mut();
        let show = user_signal::<bool>(world);
        set(world, &show, false);
    }
    settle(&mut app);
    assert!(!app.world().entity(root).contains::<RequiresDependency>());
    assert!(
        app.world()
            .entity(root)
            .contains::<OtherRequiresDependency>()
    );
    assert!(app.world().entity(root).contains::<Dependency>());
}

fn required_by_other_component_binding() -> impl View {
    view! {
        let show = signal(true);

        bsn! {
            #root
            if show {
                RequiredByOther
            }
            RequiresOther
        }
    }
}

fn relationship_binding(parent: Entity) -> impl View {
    view! {
        let show = signal(true);

        bsn! {
            #root
            if show {
                TestParent(parent)
            }
        }
    }
}

#[test]
fn conditional_component_uses_bevy_relationship_hooks() {
    let mut app = setup_app();
    let parent = app.world_mut().spawn_empty().id();
    let root = {
        let world = app.world_mut();
        let instance: ViewInstance = world
            .run_system_once(relationship_binding(parent).spawn())
            .unwrap();
        instance.root().unwrap()
    };
    settle(&mut app);
    assert_eq!(
        app.world()
            .entity(root)
            .get::<TestParent>()
            .map(|parent| parent.0),
        Some(parent)
    );
    {
        let world = app.world();
        let children = world
            .entity(parent)
            .get::<TestChildren>()
            .expect("parent should have children");
        assert_eq!(children.0, vec![root]);
    }

    {
        let world = app.world_mut();
        let show = user_signal::<bool>(world);
        set(world, &show, false);
    }
    settle(&mut app);
    assert!(app.world().entity(root).get::<TestParent>().is_none());
    let children = app.world().entity(parent).get::<TestChildren>();
    assert!(children.is_none_or(|children| children.0.is_empty()));
}

#[test]
fn removing_component_waits_until_required_by_other_components_is_gone() {
    let mut app = setup_app();
    let root = {
        let world = app.world_mut();
        let instance: ViewInstance = world
            .run_system_once(required_by_other_component_binding().spawn())
            .unwrap();
        instance.root().unwrap()
    };
    settle(&mut app);
    {
        let world = app.world_mut();
        let show = user_signal::<bool>(world);
        set(world, &show, false);
    }
    settle(&mut app);
    assert!(app.world().entity(root).contains::<RequiredByOther>());
    assert!(app.world().entity(root).contains::<RequiresOther>());

    app.world_mut().entity_mut(root).remove::<RequiresOther>();
    settle(&mut app);
    assert!(!app.world().entity(root).contains::<RequiredByOther>());
}
