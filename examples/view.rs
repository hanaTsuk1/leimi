use bevy::{
    DefaultPlugins,
    app::{App, Startup},
    camera::Camera2d,
    ecs::{hierarchy::Children, observer::On, system::Query},
    picking::events::PointerClick,
    scene::{bsn, bsn_list, on},
    ui::{FlexDirection, Node, UiRect, px, widget::Text},
    ui_widgets::Button,
};
use leimi::{LeimiPlugin, Signal, SpawnViewSystem, View, effect, signal, view};

fn main() {
    App::new()
        .add_plugins((DefaultPlugins, LeimiPlugin))
        .add_systems(Startup, app.spawn())
        .run();
}

fn app() -> impl View {
    view! {
        bsn_list! {
            Camera2d
            --
            >counter()
        }
    }
}

fn counter() -> impl View {
    view! {
        let count = signal(0u32);

        effect(|mut ctx| {
            let value = *count.get(&ctx);
            ctx.set_component::<Text>(text.get_entity(), |text| {
                text.0 = value.to_string();
            });
        });

        bsn! {
            #container
            Node {
                flex_direction: FlexDirection::Column,
                padding: UiRect::axes(px(20.), px(20.)),
            }
            Children [
                #text
                Text("")
                --
                #button
                Button
                Node {
                    padding: UiRect::axes(px(20.), px(10.)),
                }
                Text("+1")
                on(|_: On<PointerClick>, mut signals: Query<&mut Signal>| {
                    let mut signal = signals.get_mut(count.get_entity()).unwrap();
                    *signal.get_mut::<u32>() += 1;
                })
            ]
        }
    }
}
