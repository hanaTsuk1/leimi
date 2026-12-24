use bevy::{
    DefaultPlugins,
    app::{App, Startup},
    camera::Camera2d,
    color::Color,
    picking::hover::Hovered,
    scene::{bsn, bsn_list},
    ui::{BackgroundColor, BorderRadius, Node, UiRect, px, widget::Text},
    ui_widgets::Button,
};
use leimi::{LeimiPlugin, SpawnViewSystem, View, bind, component_signal, memo, view};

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
            >hover_button()
        }
    }
}

fn hover_button() -> impl View {
    view! {
        // `button` is the NodeHandle generated for `#button` below.
        let hovered = component_signal(button.clone(), |value: Option<&Hovered>| {
            value.is_some_and(Hovered::get)
        });

        let background = memo(move |ctx| {
            if *hovered.get(&ctx) {
                Color::srgb(0.20, 0.42, 0.72)
            } else {
                Color::srgb(0.16, 0.19, 0.26)
            }
        });

        bsn! {
            #button
            Button
            Hovered(false)
            Node {
                padding: UiRect::axes(px(24.), px(14.)),
                border_radius: BorderRadius::all(px(8.)),
            }
            BackgroundColor(bind(background))
            Text("Hover me")
        }
    }
}
