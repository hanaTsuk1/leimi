//! VueUse-style composable hooks built on `leimi_compose`.
//!
//! Each capability is behind a cargo feature and is mounted by adding
//! [`LeimiUsePlugin`] (or the capability's own plugin) to the app. Capability
//! plugins register shared systems once; hooks then register themselves at
//! runtime.

use bevy_app::{App, Plugin};

#[cfg(feature = "use_hover")]
pub mod use_hover;
#[cfg(feature = "use_window_size")]
pub mod use_window_size;

#[cfg(feature = "use_hover")]
pub use use_hover::{UseHoverPlugin, use_hover};
#[cfg(feature = "use_window_size")]
pub use use_window_size::{UseWindowSize, UseWindowSizePlugin, use_window_size};

/// Mounts every use capability enabled by this crate's cargo features.
pub struct LeimiUsePlugin;

impl Plugin for LeimiUsePlugin {
    fn build(&self, #[allow(unused_variables)] app: &mut App) {
        #[cfg(feature = "use_hover")]
        app.add_plugins(UseHoverPlugin);
        #[cfg(feature = "use_window_size")]
        app.add_plugins(UseWindowSizePlugin);
    }
}
