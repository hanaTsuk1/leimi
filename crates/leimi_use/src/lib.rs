//! VueUse-style composable hooks built on `leimi_compose`.
//!
//! Each capability is behind a cargo feature and is mounted by adding
//! [`LeimiUsePlugin`] (or the capability's own plugin) to the app. Capability
//! plugins register shared systems once; hooks then register themselves at
//! runtime.

use bevy_app::{App, Plugin};

#[cfg(feature = "window")]
pub mod window;

#[cfg(feature = "window")]
pub use window::{UseWindowSize, WindowUsePlugin, use_window_size};

/// Mounts every use capability enabled by this crate's cargo features.
pub struct LeimiUsePlugin;

impl Plugin for LeimiUsePlugin {
    fn build(&self, #[allow(unused_variables)] app: &mut App) {
        #[cfg(feature = "window")]
        app.add_plugins(WindowUsePlugin);
    }
}
