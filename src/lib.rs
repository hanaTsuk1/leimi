use bevy_app::{App, Plugin};

pub use leimi_reactivity::*;

pub struct LeimiPlugin;

impl Plugin for LeimiPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(ReactivityPlugin);
    }
}
