//! OpenKura core recruitment platform adapters:
//! - BOSS直聘 (`boss`, `boss_filters`, `company_profile`, `inbox`)
//! - 智联招聘 (`zhaopin`, `zhaopin_greetings`, `zhaopin_list`)
//! - 猎聘 (`liepin`, `liepin_chat`, `liepin_api`, `liepin_search`)

pub mod boss;
pub mod boss_filters;
pub mod common;
pub mod company_profile;
pub mod inbox;
pub mod js_scripts;
pub mod liepin;
pub mod liepin_api;
pub mod liepin_chat;
pub mod liepin_search;
pub mod zhaopin;
pub mod zhaopin_greetings;
pub mod zhaopin_list;

pub use boss::BossAdapter;
pub use liepin::LiepinAdapter;
pub use zhaopin::ZhaopinAdapter;
pub use zhaopin_greetings::{GreetingSettingsState, GreetingStore, InMemoryGreetingStore, ZhaopinGreetings};

use kura_types::platforms::Platform;
use kura_types::traits::{BrowserDriver, PlatformAdapter};
use std::sync::Arc;

/// Construct the matching core adapter for `Boss`, `Zhaopin`, or `Liepin`.
pub fn create_adapter(
    platform: Platform,
    driver: Option<Arc<dyn BrowserDriver>>,
    greeting_store: Option<Arc<dyn GreetingStore>>,
) -> Option<Arc<dyn PlatformAdapter>> {
    match platform {
        Platform::Boss => Some(Arc::new(match driver {
            Some(d) => BossAdapter::with_driver(d),
            None => BossAdapter::new(),
        })),
        Platform::Zhaopin => Some(Arc::new(ZhaopinAdapter::with_driver_and_store(
            driver,
            greeting_store.unwrap_or_else(|| Arc::new(InMemoryGreetingStore::default())),
        ))),
        Platform::Liepin => Some(Arc::new(match driver {
            Some(d) => LiepinAdapter::with_driver(d),
            None => LiepinAdapter::new(),
        })),
        _ => None,
    }
}
