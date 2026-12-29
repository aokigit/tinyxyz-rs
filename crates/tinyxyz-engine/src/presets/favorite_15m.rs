//! Backwards-compatible aliases for [`super::favorite`].
//!
//! Prefer [`crate::presets::FavoriteStrategy`] and [`crate::presets::FavoriteConfig`].

use super::favorite::{FavoriteConfig, FavoriteStrategy};

#[deprecated(since = "0.3.1", note = "use FavoriteStrategy instead")]
pub type Favorite15m = FavoriteStrategy;

#[deprecated(since = "0.3.1", note = "use FavoriteConfig instead")]
pub type Favorite15mConfig = FavoriteConfig;
