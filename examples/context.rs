//! Demonstrates a context value provided by the top-level view and read by
//! descendants without threading the value through intermediate views.

use bevy::{
    DefaultPlugins,
    app::{App, Startup},
    camera::Camera2d,
    color::Color,
    ecs::{hierarchy::Children, observer::On},
    picking::events::PointerClick,
    scene::{bsn, bsn_list, on},
    ui::{BackgroundColor, BorderRadius, FlexDirection, Node, UiRect, px, widget::Text},
    ui_widgets::Button,
};
use leimi::{
    LeimiPlugin, SignalHandle, SignalQuery, SpawnViewSystem, View, bind, context_key, memo,
    provide_context, signal, use_context, view,
};

#[derive(Clone, Copy, PartialEq)]
enum Theme {
    Light,
    Dark,
}

context_key!(THEME, SignalHandle<Theme>);

fn main() {
    App::new()
        .add_plugins((DefaultPlugins, LeimiPlugin))
        .add_systems(Startup, app.spawn())
        .run();
}

fn app() -> impl View {
    view! {
        let theme = signal(Theme::Light);
        provide_context(&THEME, theme.clone());

        bsn_list! {
            Camera2d
            --
            >page()
        }
    }
}

fn page() -> impl View {
    view! {
        let theme = use_context(&THEME);
        let background = memo(|ctx| match *theme.get(&ctx) {
            Theme::Light => Color::srgb(0.92, 0.93, 0.97),
            Theme::Dark => Color::srgb(0.07, 0.08, 0.12),
        });

        bsn! {
            #root
            Node {
                flex_direction: FlexDirection::Column,
                row_gap: px(12.),
                padding: UiRect::all(px(24.)),
                border_radius: BorderRadius::all(px(12.)),
            }
            BackgroundColor(bind(background))
            Children [
                Text("Context theme")
                --
                >theme_button()
            ]
        }
    }
}

fn theme_button() -> impl View {
    view! {
        let theme = use_context(&THEME);

        bsn! {
            #button
            Button
            Node {
                padding: UiRect::axes(px(16.), px(10.)),
                border_radius: BorderRadius::all(px(8.)),
            }
            BackgroundColor(Color::srgb(0.16, 0.19, 0.26))
            Text("Toggle theme")
            on(|_: On<PointerClick>, mut signals: SignalQuery| {
                signals.set(&theme, |value| {
                    *value = match *value {
                        Theme::Light => Theme::Dark,
                        Theme::Dark => Theme::Light,
                    };
                });
            })
        }
    }
}
