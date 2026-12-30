//! Values fixed when the binary is built, for packages (Nix, images). The
//! runtime sources (TOML file, environment, CLI flags) override the data
//! directory; the config file path is only a default.

pub const SPEICHR_COMPTIME__DATA_DIR: Option<&str> = option_env!("SPEICHR_COMPTIME__DATA_DIR");

pub const SPEICHR_COMPTIME__CONFIG_FILE: Option<&str> =
    option_env!("SPEICHR_COMPTIME__CONFIG_FILE");
