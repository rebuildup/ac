use std::collections::{BTreeMap, BTreeSet};

use toml_edit::{Array, InlineTable, Item, Table, Value};

use crate::error::Result;

use super::{declaration, invalid};

#[derive(Default, PartialEq, Eq)]
pub(super) enum Selection {
    #[default]
    All,
    None,
    Selected(BTreeSet<String>),
}

impl Selection {
    pub(super) fn parse(item: &Item) -> Result<Self> {
        match item.as_str() {
            Some("all") => Ok(Self::All),
            Some("none") => Ok(Self::None),
            _ => strings(item.as_value()).map(Self::Selected).ok_or_else(|| {
                invalid("dependencies must be \"all\", \"none\", or a list of distinct crate names")
            }),
        }
    }

    pub(super) fn manifest(
        &self,
        official: &Item,
        overrides: &BTreeMap<String, DependencyOverride>,
    ) -> Result<Item> {
        let dependencies = official
            .as_table_like()
            .ok_or_else(|| invalid("snapshot has no dependencies table"))?;
        let mut selected = match self {
            Self::All => official.clone(),
            Self::None => Item::Table(Table::new()),
            Self::Selected(names) => {
                let mut table = Table::new();
                for name in names {
                    let item = dependencies.get(name).ok_or_else(|| {
                        invalid(format!("dependency `{name}` is absent from the snapshot"))
                    })?;
                    table.insert(name, item.clone());
                }
                Item::Table(table)
            }
        };
        let table = selected
            .as_table_like_mut()
            .expect("selected dependencies table");
        for (name, change) in overrides {
            let item = table.get_mut(name).ok_or_else(|| {
                invalid(format!("dependency override for unselected crate `{name}`"))
            })?;
            change.apply(item);
        }
        Ok(selected)
    }
}

#[derive(PartialEq)]
pub(super) struct DependencyOverride {
    version: Option<String>,
    features: Option<BTreeSet<String>>,
    default_features: Option<bool>,
}

impl DependencyOverride {
    pub(super) fn parse(name: &str, item: &Item) -> Result<Self> {
        let unsupported = || invalid(format!("invalid dependency override for `{name}`"));
        let table = item.as_table_like().ok_or_else(unsupported)?;
        let mut change = Self {
            version: None,
            features: None,
            default_features: None,
        };
        if table.is_empty() {
            return Err(unsupported());
        }
        for (key, item) in table.iter() {
            match key {
                "version" => {
                    let version = item
                        .as_str()
                        .filter(|version| declaration::exact_version(version))
                        .ok_or_else(unsupported)?;
                    change.version = Some(format!("={version}"));
                }
                "features" => {
                    change.features = Some(strings(item.as_value()).ok_or_else(unsupported)?);
                }
                "default-features" => {
                    change.default_features = Some(item.as_bool().ok_or_else(unsupported)?);
                }
                _ => return Err(unsupported()),
            }
        }
        Ok(change)
    }

    fn apply(&self, item: &mut Item) {
        if self.features.is_none() && self.default_features.is_none() && item.is_str() {
            *item = toml_edit::value(self.version.as_deref().expect("validated version override"));
            return;
        }
        let mut dependency = item.as_inline_table().cloned().unwrap_or_else(|| {
            let mut table = InlineTable::new();
            table.insert(
                "version",
                Value::from(item.as_str().expect("validated version")),
            );
            table
        });
        if let Some(version) = &self.version {
            dependency.insert("version", Value::from(version.as_str()));
        }
        if let Some(features) = &self.features {
            let features: Array = features.iter().map(String::as_str).collect();
            dependency.insert("features", Value::from(features));
        }
        if let Some(default_features) = self.default_features {
            dependency.insert("default-features", Value::from(default_features));
        }
        dependency.fmt();
        *item = Item::Value(Value::InlineTable(dependency));
    }
}

fn strings(item: Option<&Value>) -> Option<BTreeSet<String>> {
    let array = item?.as_array()?;
    let values: BTreeSet<_> = array
        .iter()
        .map(|value| value.as_str().filter(|s| !s.is_empty()).map(str::to_owned))
        .collect::<Option<_>>()?;
    (values.len() == array.len()).then_some(values)
}
