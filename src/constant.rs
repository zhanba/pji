pub const APP_NAME: &str = "pji";
pub const APP_CONFIG_NAME: &str = "config";
pub const APP_DATA_NAME: &str = "data";
pub const DEFAULT_WORKSPACE_NAME: &str = "pji";
pub const APP_METADATA_VERSION_V1: &str = "0.1.0";
/// Days without activity before `pji stale` reports a repository. Roughly two
/// release cycles: long enough that a dormant side project is genuinely idle.
pub const DEFAULT_STALE_IDLE_DAYS: i64 = 180;
