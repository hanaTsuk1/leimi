//! Demonstrates an async source wrapped by nested error and loading
//! boundaries.
//!
//! - `Next` changes the request input.
//! - `Refresh` re-runs the same request.
//! - `Fail next request` makes the next request fail, showing the `errored`
//!   fallback.
//! - `Retry` sends the reset operation that retries the failed source.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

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
    AsyncHandle, AsyncStatus, LeimiPlugin, Operation, Operations, ReadSignalHandle, SignalHandle,
    SignalQuery, SpawnViewSystem, View, async_memo, bind, errored, loading, memo, refresh, signal,
    view,
};

#[derive(Clone, Debug, PartialEq)]
struct Profile {
    name: &'static str,
    note: String,
}

fn main() {
    App::new()
        .add_plugins((DefaultPlugins, LeimiPlugin))
        .add_systems(Startup, app.spawn())
        .run();
}

fn app() -> impl View {
    let fail_next = Arc::new(AtomicBool::new(false));

    view! {
        let id = signal(1u32);
        let profile = async_memo(|ctx| {
            let current_id = *id.get(&ctx);
            let fail = fail_next.swap(false, Ordering::SeqCst);
            fetch_profile(current_id, fail)
        });

        bsn_list! {
            Camera2d
            --
            >page(id, fail_next, profile)
        }
    }
}

fn page(
    id: SignalHandle<u32>,
    fail_next: Arc<AtomicBool>,
    profile: AsyncHandle<Profile, &'static str>,
) -> impl View {
    view! {
        bsn! {
            #root
            Node {
                flex_direction: FlexDirection::Column,
                row_gap: px(16.),
                padding: UiRect::all(px(24.)),
                min_width: px(520.),
                border_radius: BorderRadius::all(px(12.)),
            }
            BackgroundColor(Color::srgb(0.07, 0.08, 0.12))
            Children [
                >controls(id, fail_next, profile)
                --
                >errored(
                    profile,
                    error_panel,
                    |profile| loading(profile, loading_panel, profile_view),
                )
            ]
        }
    }
}

fn controls(
    id: SignalHandle<u32>,
    fail_next: Arc<AtomicBool>,
    profile: AsyncHandle<Profile, &'static str>,
) -> impl View {
    view! {
        let refresh_profile = profile.clone();
        let fail_profile = profile.clone();
        let title = memo(|ctx| format!("Profile #{}", *id.get(&ctx)));

        bsn! {
            #root
            Node {
                flex_direction: FlexDirection::Row,
                column_gap: px(10.),
                row_gap: px(8.),
            }
            Children [
                Text(bind(title))
                --
                #next
                Button
                Node {
                    padding: UiRect::axes(px(16.), px(10.)),
                    border_radius: BorderRadius::all(px(8.)),
                }
                BackgroundColor(Color::srgb(0.16, 0.19, 0.26))
                Text("Next")
                on(|_: On<PointerClick>, mut signals: SignalQuery| {
                    signals.set(&id, |value| *value = value.wrapping_add(1));
                })
                --
                #refresh_button
                Button
                Node {
                    padding: UiRect::axes(px(16.), px(10.)),
                    border_radius: BorderRadius::all(px(8.)),
                }
                BackgroundColor(Color::srgb(0.16, 0.19, 0.26))
                Text("Refresh")
                on(|_: On<PointerClick>, mut signals: SignalQuery| {
                    refresh(&refresh_profile, &mut signals);
                })
                --
                #fail
                Button
                Node {
                    padding: UiRect::axes(px(16.), px(10.)),
                    border_radius: BorderRadius::all(px(8.)),
                }
                BackgroundColor(Color::srgb(0.31, 0.15, 0.17))
                Text("Fail next request")
                on(|_: On<PointerClick>, mut signals: SignalQuery| {
                    fail_next.store(true, Ordering::SeqCst);
                    refresh(&fail_profile, &mut signals);
                })
            ]
        }
    }
}

fn loading_panel() -> impl View {
    view! {
        bsn! {
            Node {
                padding: UiRect::all(px(20.)),
                border_radius: BorderRadius::all(px(8.)),
            }
            BackgroundColor(Color::srgb(0.10, 0.12, 0.18))
            Text("Loading profile...")
        }
    }
}

fn profile_view(profile: ReadSignalHandle<Profile>) -> impl View {
    view! {
        let name = memo(|ctx| profile.get(&ctx).name.to_owned());
        let note = memo(|ctx| profile.get(&ctx).note.clone());

        bsn! {
            #root
            Node {
                flex_direction: FlexDirection::Column,
                row_gap: px(8.),
                padding: UiRect::all(px(20.)),
                border_radius: BorderRadius::all(px(8.)),
            }
            BackgroundColor(Color::srgb(0.10, 0.16, 0.13))
            Children [
                Text(bind(name))
                --
                Text(bind(note))
            ]
        }
    }
}

fn error_panel(
    status: ReadSignalHandle<AsyncStatus<&'static str>>,
    reset: Operation<()>,
) -> impl View {
    view! {
        let message = memo(|ctx| match status.get(&ctx) {
            AsyncStatus::Failed { error, .. } => format!("Load failed: {error}"),
            _ => "Load failed".to_owned(),
        });

        bsn! {
            #root
            Node {
                flex_direction: FlexDirection::Column,
                row_gap: px(12.),
                padding: UiRect::all(px(20.)),
                border_radius: BorderRadius::all(px(8.)),
            }
            BackgroundColor(Color::srgb(0.30, 0.10, 0.12))
            Children [
                Text(bind(message))
                --
                #retry
                Button
                Node {
                    padding: UiRect::axes(px(16.), px(10.)),
                    border_radius: BorderRadius::all(px(8.)),
                }
                BackgroundColor(Color::srgb(0.55, 0.18, 0.20))
                Text("Retry")
                on(|_: On<PointerClick>, mut operations: Operations| {
                    operations.send(&reset, ());
                })
            ]
        }
    }
}

async fn fake_delay() {
    let (sender, receiver) = async_channel::unbounded();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(700));
        let _ = sender.try_send(());
    });
    let _ = receiver.recv().await;
}

async fn fetch_profile(id: u32, fail: bool) -> Result<Profile, &'static str> {
    fake_delay().await;
    if fail {
        return Err("simulated network failure");
    }
    let names = ["Ada", "Linus", "Grace", "Ken"];
    Ok(Profile {
        name: names[(id as usize) % names.len()],
        note: format!("Request #{id} completed"),
    })
}
