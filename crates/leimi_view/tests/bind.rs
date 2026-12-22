use bevy_app::{App, TaskPoolPlugin};
use bevy_asset::{AssetApp, AssetPlugin, Handle};
use bevy_ecs::{
    component::Component,
    entity::Entity,
    hierarchy::Children,
    query::{With, Without},
    system::RunSystemOnce,
    template::FromTemplate,
    world::World,
};
use bevy_image::Image;
use bevy_scene::{ScenePlugin, bsn};
use leimi_reactivity::{Effect, Memo, ReactivityPlugin, Signal, SignalHandle, WorldReactivityExt};
use leimi_view::{View, ViewInstance, ViewPlugin, bind, memo, signal, view};

#[derive(Component, Default, Clone, Debug, PartialEq)]
struct Label {
    text: String,
}

#[derive(Component, Clone, FromTemplate)]
struct Portrait {
    image: Handle<Image>,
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
    app.init_asset::<Image>();
    app
}

fn settle(app: &mut App) {
    app.update();
    app.update();
}

fn bound_view() -> impl View {
    view! {
        let title = signal("hello");
        let count = signal(3u32);

        bsn! {
            #root
            Children [
                #label
                Label {
                    text: bind(title),
                }
                --
                Label {
                    text: bind(count),
                }
                --
                Label {
                    text: "static",
                }
            ]
        }
    }
}

fn labels(world: &mut World) -> Vec<String> {
    let mut labels = world
        .query::<&Label>()
        .iter(world)
        .map(|label| label.text.clone())
        .collect::<Vec<_>>();
    labels.sort();
    labels
}

fn signal_entity<T: 'static>(world: &mut World) -> Entity {
    world
        .query_filtered::<Entity, (With<Signal>, Without<Memo>)>()
        .iter(world)
        .find(|&entity| {
            world
                .entity(entity)
                .get::<Signal>()
                .is_some_and(|signal| signal.try_get::<T>().is_some())
        })
        .expect("signal should exist")
}

#[test]
fn binds_named_and_unnamed_component_fields() {
    let mut app = setup_app();
    let root = {
        let world = app.world_mut();
        let instance: ViewInstance = world.run_system_once(bound_view().spawn()).unwrap();
        instance.root().unwrap()
    };

    settle(&mut app);
    assert_eq!(labels(app.world_mut()), ["3", "hello", "static"]);
    assert_eq!(
        app.world_mut()
            .entity(root)
            .get::<Children>()
            .unwrap()
            .len(),
        3
    );

    {
        let world = app.world_mut();
        let text_signal = signal_entity::<&'static str>(world);
        let count_signal = signal_entity::<u32>(world);
        *world
            .entity_mut(text_signal)
            .get_mut::<Signal>()
            .unwrap()
            .get_mut::<&'static str>() = "world";
        *world
            .entity_mut(count_signal)
            .get_mut::<Signal>()
            .unwrap()
            .get_mut::<u32>() = 42;
    }
    settle(&mut app);
    assert_eq!(labels(app.world_mut()), ["42", "static", "world"]);
}

fn outer_handle_view(title: SignalHandle<String>) -> impl View {
    view! {
        bsn! {
            #label
            Label {
                text: bind(title),
            }
        }
    }
}

#[test]
fn binding_captures_outer_handles() {
    let mut app = setup_app();
    let (root, signal) = {
        let world = app.world_mut();
        let owner = world.spawn_owner().id();
        let signal = world.spawn_signal("outer".to_string(), owner).id();
        let handle = SignalHandle::from_entity(signal);
        let instance: ViewInstance = world
            .run_system_once(outer_handle_view(handle).spawn())
            .unwrap();
        (instance.root().unwrap(), signal)
    };

    settle(&mut app);
    assert_eq!(
        app.world_mut().entity(root).get::<Label>().unwrap().text,
        "outer"
    );

    *app.world_mut()
        .entity_mut(signal)
        .get_mut::<Signal>()
        .unwrap()
        .get_mut::<String>() = "changed".to_string();
    settle(&mut app);
    assert_eq!(
        app.world_mut().entity(root).get::<Label>().unwrap().text,
        "changed"
    );
}

#[cfg(feature = "asset")]
fn asset_view() -> impl View {
    view! {
        let path = signal("ui/card.png".to_string());

        bsn! {
            #portrait
            Portrait {
                image: bind(path),
            }
        }
    }
}

#[cfg(feature = "asset")]
#[test]
fn binding_loads_assets_from_string_signals() {
    let mut app = setup_app();
    let root = {
        let world = app.world_mut();
        let instance: ViewInstance = world.run_system_once(asset_view().spawn()).unwrap();
        instance.root().unwrap()
    };

    settle(&mut app);
    let world = app.world_mut();
    let handle = world.entity(root).get::<Portrait>().unwrap().image.clone();
    assert_eq!(
        handle.path(),
        Some(&bevy_asset::AssetPath::from("ui/card.png".to_string()))
    );
}

fn cleanup_view() -> impl View {
    view! {
        let title = signal("cleanup");

        bsn! {
            #root
            Label {
                text: bind(title),
            }
        }
    }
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
fn binding_effects_are_owned_by_the_view() {
    let mut app = setup_app();
    let root = {
        let world = app.world_mut();
        let instance: ViewInstance = world.run_system_once(cleanup_view().spawn()).unwrap();
        instance.root().unwrap()
    };
    settle(&mut app);
    // one signal for `title`, one generated effect for the binding
    assert_eq!(reactivity_counts(app.world_mut()), (1, 0, 1));

    {
        let world = app.world_mut();
        world.entity_mut(root).despawn();
        world.flush();
    }
    assert_eq!(reactivity_counts(app.world_mut()), (0, 0, 0));
    let _ = labels(app.world_mut());
}

#[derive(Component, Default, Clone, FromTemplate, Debug, PartialEq)]
struct Tag(String);

fn tuple_view() -> impl View {
    view! {
        let count = signal(7u32);

        bsn! {
            #tag
            Tag(bind(count))
        }
    }
}

#[test]
fn binds_tuple_component_fields() {
    let mut app = setup_app();
    let root = {
        let world = app.world_mut();
        let instance: ViewInstance = world.run_system_once(tuple_view().spawn()).unwrap();
        instance.root().unwrap()
    };
    settle(&mut app);
    assert_eq!(app.world_mut().entity(root).get::<Tag>().unwrap().0, "7");

    let signal = {
        let world = app.world_mut();
        signal_entity::<u32>(world)
    };
    *app.world_mut()
        .entity_mut(signal)
        .get_mut::<Signal>()
        .unwrap()
        .get_mut::<u32>() = 9;
    settle(&mut app);
    assert_eq!(app.world_mut().entity(root).get::<Tag>().unwrap().0, "9");
}

#[derive(Component, Default, Clone, Debug, PartialEq)]
struct Card {
    title: String,
    subtitle: String,
}

fn multi_field_view() -> impl View {
    view! {
        let title = signal("Title");
        let count = signal(2u32);

        bsn! {
            #card
            Card {
                title: bind(title),
                subtitle: bind(count),
            }
        }
    }
}

#[test]
fn one_effect_updates_all_bound_fields_of_a_component() {
    let mut app = setup_app();
    let root = {
        let world = app.world_mut();
        let instance: ViewInstance = world.run_system_once(multi_field_view().spawn()).unwrap();
        instance.root().unwrap()
    };
    settle(&mut app);
    {
        let world = app.world_mut();
        let card = world.entity(root).get::<Card>().unwrap();
        assert_eq!(card.title, "Title");
        assert_eq!(card.subtitle, "2");
        // one user signal for title, one for count, one binding effect
        assert_eq!(reactivity_counts(world), (2, 0, 1));
    }

    let count = {
        let world = app.world_mut();
        signal_entity::<u32>(world)
    };
    *app.world_mut()
        .entity_mut(count)
        .get_mut::<Signal>()
        .unwrap()
        .get_mut::<u32>() = 3;
    settle(&mut app);
    assert_eq!(
        app.world_mut().entity(root).get::<Card>().unwrap().subtitle,
        "3"
    );
}

fn conditional_binding_view() -> impl View {
    view! {
        let show = signal(true);
        let title = signal("branch");

        bsn! {
            #root
            Children [
                if show {
                    Label {
                        text: bind(title),
                    }
                }
            ]
        }
    }
}

#[test]
fn conditional_branch_can_bind_fields() {
    let mut app = setup_app();
    let root = {
        let world = app.world_mut();
        let instance: ViewInstance = world
            .run_system_once(conditional_binding_view().spawn())
            .unwrap();
        instance.root().unwrap()
    };
    settle(&mut app);
    assert_eq!(labels(app.world_mut()), ["branch"]);

    let show = {
        let world = app.world_mut();
        signal_entity::<bool>(world)
    };
    *app.world_mut()
        .entity_mut(show)
        .get_mut::<Signal>()
        .unwrap()
        .get_mut::<bool>() = false;
    settle(&mut app);
    assert_eq!(labels(app.world_mut()), Vec::<String>::new());
    // only the show and title signals remain; the branch effect is gone
    assert_eq!(reactivity_counts(app.world_mut()), (2, 1, 0));

    *app.world_mut()
        .entity_mut(show)
        .get_mut::<Signal>()
        .unwrap()
        .get_mut::<bool>() = true;
    settle(&mut app);
    assert_eq!(labels(app.world_mut()), ["branch"]);
    let _ = root;
}

fn qualified_bind_view() -> impl View {
    view! {
        let title = signal("qualified");

        bsn! {
            #label
            Label {
                text: leimi_view::bind(title),
            }
        }
    }
}

#[test]
fn binding_accepts_qualified_bind_paths() {
    let mut app = setup_app();
    let root = {
        let world = app.world_mut();
        let instance: ViewInstance = world
            .run_system_once(qualified_bind_view().spawn())
            .unwrap();
        instance.root().unwrap()
    };
    settle(&mut app);
    assert_eq!(
        app.world_mut().entity(root).get::<Label>().unwrap().text,
        "qualified"
    );
}

fn memo_bound_view() -> impl View {
    view! {
        let count = signal(2u32);
        let doubled = memo(|ctx| *count.get(&ctx) * 2);

        bsn! {
            #label
            Label {
                text: bind(doubled),
            }
        }
    }
}

#[test]
fn binding_accepts_memo_handles() {
    let mut app = setup_app();
    let root = {
        let world = app.world_mut();
        let instance: ViewInstance = world.run_system_once(memo_bound_view().spawn()).unwrap();
        instance.root().unwrap()
    };

    settle(&mut app);
    assert_eq!(
        app.world_mut().entity(root).get::<Label>().unwrap().text,
        "4"
    );

    let count = {
        let world = app.world_mut();
        signal_entity::<u32>(world)
    };
    *app.world_mut()
        .entity_mut(count)
        .get_mut::<Signal>()
        .unwrap()
        .get_mut::<u32>() = 5;
    settle(&mut app);
    assert_eq!(
        app.world_mut().entity(root).get::<Label>().unwrap().text,
        "10"
    );
}

#[cfg(feature = "ui")]
mod bevy_builtins {
    use super::setup_app;
    use bevy_asset::AssetApp;
    use bevy_ecs::system::RunSystemOnce;
    use bevy_scene::bsn;
    use bevy_text::{Font, FontSize, FontSource, TextFont};
    use bevy_ui::{
        Node, Val,
        widget::{ImageNode, Text},
    };
    use leimi_view::{View, ViewInstance, bind, signal, view};

    fn setup_ui_app() -> bevy_app::App {
        let mut app = setup_app();
        app.init_asset::<Font>();
        app
    }

    fn builtin_view() -> impl View {
        view! {
            let title = signal("builtin");
            let size = signal(24.0f32);
            let width = signal(120.0f32);
            let font_path = signal("fonts/test.ttf".to_string());

            bsn! {
                #root
                Text(bind(title))
                TextFont {
                    font: bind(font_path),
                    font_size: bind(size),
                }
                Node {
                    width: bind(width),
                }
            }
        }
    }

    fn image_view() -> impl View {
        view! {
            let path = signal("ui/card.png");

            bsn! {
                #image
                ImageNode {
                    image: bind(path),
                }
            }
        }
    }

    #[test]
    fn binds_bevy_text_and_node_fields() {
        let mut app = setup_ui_app();
        let root = {
            let world = app.world_mut();
            let instance: ViewInstance = world.run_system_once(builtin_view().spawn()).unwrap();
            instance.root().unwrap()
        };

        app.update();
        app.update();
        let world = app.world_mut();
        assert_eq!(world.entity(root).get::<Text>().unwrap().0, "builtin");
        assert_eq!(
            world.entity(root).get::<TextFont>().unwrap().font_size,
            FontSize::Px(24.0)
        );
        assert!(matches!(
            world.entity(root).get::<TextFont>().unwrap().font,
            FontSource::Handle(_)
        ));
        assert_eq!(
            world.entity(root).get::<Node>().unwrap().width,
            Val::Px(120.0)
        );
    }

    #[test]
    fn binds_bevy_image_node_field() {
        let mut app = setup_ui_app();
        let root = {
            let world = app.world_mut();
            let instance: ViewInstance = world.run_system_once(image_view().spawn()).unwrap();
            instance.root().unwrap()
        };

        app.update();
        app.update();
        let world = app.world_mut();
        let handle = world.entity(root).get::<ImageNode>().unwrap().image.clone();
        assert_eq!(
            handle.path(),
            Some(&bevy_asset::AssetPath::from("ui/card.png".to_string()))
        );
    }
}
