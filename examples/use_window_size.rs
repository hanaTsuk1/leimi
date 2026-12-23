use bevy::{
    DefaultPlugins,
    app::{App, Startup},
    camera::Camera2d,
    color::Color,
    ecs::{hierarchy::Children, observer::On},
    math::Vec2,
    picking::events::PointerClick,
    scene::{bsn, bsn_list, on},
    ui::{BackgroundColor, BorderRadius, FlexDirection, FlexWrap, Node, UiRect, px, widget::Text},
    ui_widgets::Button,
};
use leimi::{LeimiPlugin, Operation, Operations, SpawnViewSystem, View, bind, memo, view};
use leimi_use::{LeimiUsePlugin, use_window_size};

fn main() {
    App::new()
        .add_plugins((DefaultPlugins, LeimiPlugin, LeimiUsePlugin))
        .add_systems(Startup, app.spawn())
        .run();
}

fn app() -> impl View {
    view! {
        bsn_list! {
            Camera2d
            --
            >window_panel()
        }
    }
}

fn window_panel() -> impl View {
    view! {
        let window = use_window_size();
        let size = window.size;
        let set_size = window.set_size;

        let label = memo(move |ctx| {
            let size = *size.get(&ctx);
            format!("Window size: {:.0} x {:.0}", size.x, size.y)
        });

        bsn! {
            #root
            Node {
                flex_direction: FlexDirection::Column,
                row_gap: px(16.),
                padding: UiRect::all(px(24.)),
                min_width: px(360.),
                border_radius: BorderRadius::all(px(12.)),
            }
            BackgroundColor(Color::srgb(0.07, 0.08, 0.12))
            Children [
                #current_size
                Text(bind(label))
                --
                >preset_row(set_size)
            ]
        }
    }
}

fn preset_row(set_size: Operation<Vec2>) -> impl View {
    view! {
        bsn! {
            #root
            Node {
                flex_direction: FlexDirection::Row,
                column_gap: px(8.),
                row_gap: px(8.),
                flex_wrap: FlexWrap::Wrap,
            }
            Children [
                >preset_button("640 x 480", Vec2::new(640., 480.), set_size.clone())
                --
                >preset_button("800 x 600", Vec2::new(800., 600.), set_size.clone())
                --
                >preset_button("1280 x 720", Vec2::new(1280., 720.), set_size.clone())
                --
                >preset_button("1920 x 1080", Vec2::new(1920., 1080.), set_size.clone())
            ]
        }
    }
}

fn preset_button(label: &'static str, target: Vec2, set_size: Operation<Vec2>) -> impl View {
    view! {
        bsn! {
            #button
            Button
            Node {
                padding: UiRect::axes(px(16.), px(10.)),
                border_radius: BorderRadius::all(px(8.)),
            }
            BackgroundColor(Color::srgb(0.16, 0.19, 0.26))
            Text(label)
            on(|_: On<PointerClick>, mut operations: Operations| {
                operations.send(&set_size, target);
            })
        }
    }
}
