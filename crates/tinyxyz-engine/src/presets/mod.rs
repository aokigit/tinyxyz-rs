//! Out-of-the-box strategy presets ready to run with zero modification.

pub mod favorite;
pub mod favorite_15m;
pub mod underdog_2m;

pub use favorite::{FavoriteConfig, FavoriteStrategy};
#[allow(deprecated)]
pub use favorite_15m::{Favorite15m, Favorite15mConfig};
pub use underdog_2m::{Underdog2m, Underdog2mConfig};
