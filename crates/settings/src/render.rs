use std::fmt::Write;

use provcfg::{Category, Provenance, Secret, erased_serde};
use serde::Serialize;

use crate::settings::{SettingsError, SettingsProv};

/// Renders every set value as TOML with the source that set it, as `speichr
/// config show` prints it. A secret shows only that it is set. Unset optional
/// values are left out.
pub fn render_config(prov: &SettingsProv) -> Result<String, SettingsError> {
    let mut out = String::new();
    let mut section = String::new();
    let mut failure = None;
    prov.walk_leaves("", &mut |path, value, category, is_secret| {
        if failure.is_some() {
            return;
        }
        let Some((leaf_section, field)) = path.split_once('.') else {
            return;
        };
        let shown = match shown_value(value, is_secret) {
            Ok(Some(shown)) => shown,
            Ok(None) => return,
            Err(source) => {
                failure = Some(SettingsError::Render {
                    key: path.to_string(),
                    source,
                });
                return;
            }
        };
        if leaf_section != section {
            if !section.is_empty() {
                out.push('\n');
            }
            let _ = writeln!(out, "[{leaf_section}]");
            section = leaf_section.to_string();
        }
        let source = source_label(category);
        let _ = writeln!(out, "{field} = {shown} # source: {source}");
    });
    failure.map_or(Ok(out), Err)
}

/// The TOML text of a value, `None` for an unset optional value.
fn shown_value(
    value: &dyn erased_serde::Serialize,
    is_secret: bool,
) -> Result<Option<String>, toml::ser::Error> {
    #[derive(Serialize)]
    struct Leaf<'a> {
        value: Erased<'a>,
    }

    struct Erased<'a>(&'a dyn erased_serde::Serialize);

    impl Serialize for Erased<'_> {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            erased_serde::serialize(self.0, serializer)
        }
    }

    // TOML has no null: a table leaves an unset (`None`) field out
    let mut table = toml::Table::try_from(Leaf {
        value: Erased(value),
    })?;
    Ok(table.remove("value").map(|value| {
        if is_secret {
            format!("\"{}\"", Secret::MASK)
        } else {
            value.to_string()
        }
    }))
}

fn source_label(category: Category) -> &'static str {
    match category {
        Category::File => "toml",
        other => other.as_str(),
    }
}
