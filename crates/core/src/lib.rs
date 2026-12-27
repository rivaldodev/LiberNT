//! Base compartilhada por todos os executáveis do Vitral.

pub mod alloc;
pub mod http;
pub mod i18n;
pub mod logging;
pub mod paths;
pub mod process_stats;
pub mod safefile;
pub mod settings;
pub mod winver;

pub const APP_NAME: &str = "VitralNT";
