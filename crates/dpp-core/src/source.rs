use std::fs;
use std::path::Path;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::{DppError, DppResult};
use crate::paths::{sources_config_path, write_replace_atomic};

pub const DEFAULT_SOURCE_PRIORITY: u32 = 100;
pub const DEFAULT_MODRINTH_PRIORITY: u32 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceType {
    Modrinth,
    Static,
}

impl SourceType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Modrinth => "modrinth",
            Self::Static => "static",
        }
    }
}

impl FromStr for SourceType {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "modrinth" => Ok(Self::Modrinth),
            "static" => Ok(Self::Static),
            _ => Err(format!(
                "unsupported source type {value:?}; expected modrinth or static"
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceConfig {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: SourceType,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default = "default_priority")]
    pub priority: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

impl SourceConfig {
    pub fn new(
        name: impl Into<String>,
        kind: SourceType,
        url: Option<String>,
        priority: u32,
        enabled: bool,
    ) -> Self {
        Self {
            name: name.into(),
            kind,
            enabled,
            priority,
            url,
        }
    }

    pub fn validate(&self) -> DppResult<()> {
        validate_source_name(&self.name)?;
        match self.kind {
            SourceType::Static => {
                let Some(url) = self.url.as_deref() else {
                    return Err(DppError::SourceInvalid {
                        name: self.name.clone(),
                        reason: "static source requires --url".to_owned(),
                    });
                };
                if url.trim().is_empty()
                    || !(url.starts_with("https://")
                        || url.starts_with("http://")
                        || url.starts_with("file://"))
                {
                    return Err(DppError::SourceInvalid {
                        name: self.name.clone(),
                        reason: "static source URL must start with https://, http://, or file://"
                            .to_owned(),
                    });
                }
            }
            SourceType::Modrinth => {
                if self.url.is_some() {
                    return Err(DppError::SourceInvalid {
                        name: self.name.clone(),
                        reason: "modrinth source does not accept --url".to_owned(),
                    });
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourcesConfig {
    #[serde(default)]
    pub source: Vec<SourceConfig>,
}

impl Default for SourcesConfig {
    fn default() -> Self {
        Self::default_modrinth()
    }
}

impl SourcesConfig {
    pub fn default_modrinth() -> Self {
        Self {
            source: vec![SourceConfig::new(
                "modrinth",
                SourceType::Modrinth,
                None,
                DEFAULT_MODRINTH_PRIORITY,
                true,
            )],
        }
    }

    pub fn load(path: &Path) -> DppResult<Self> {
        if !path.exists() {
            return Ok(Self::default_modrinth());
        }
        let contents = fs::read_to_string(path).map_err(|source| DppError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        let config: Self = toml::from_str(&contents).map_err(|source| DppError::TomlRead {
            path: path.to_path_buf(),
            source,
        })?;
        config.validate()?;
        Ok(config)
    }

    pub fn load_default() -> DppResult<Self> {
        Self::load(&sources_config_path())
    }

    pub fn save(&self, path: &Path) -> DppResult<()> {
        self.validate()?;
        let mut normalized = self.clone();
        normalized.source.sort_by(|left, right| {
            left.priority
                .cmp(&right.priority)
                .then_with(|| left.name.cmp(&right.name))
        });
        let contents = toml::to_string_pretty(&normalized)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|source| DppError::CreateDir {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        write_replace_atomic(path, contents.as_bytes())
    }

    pub fn save_default(&self) -> DppResult<()> {
        self.save(&sources_config_path())
    }

    pub fn validate(&self) -> DppResult<()> {
        let mut seen = std::collections::BTreeSet::new();
        for source in &self.source {
            source.validate()?;
            if !seen.insert(source.name.as_str()) {
                return Err(DppError::SourceInvalid {
                    name: source.name.clone(),
                    reason: "source name is duplicated".to_owned(),
                });
            }
        }
        Ok(())
    }

    pub fn add(&mut self, source: SourceConfig) -> DppResult<()> {
        source.validate()?;
        if self
            .source
            .iter()
            .any(|existing| existing.name == source.name)
        {
            return Err(DppError::SourceExists(source.name));
        }
        self.source.push(source);
        Ok(())
    }

    pub fn remove(&mut self, name: &str) -> DppResult<SourceConfig> {
        let Some(index) = self.source.iter().position(|source| source.name == name) else {
            return Err(DppError::SourceMissing(name.to_owned()));
        };
        Ok(self.source.remove(index))
    }

    pub fn ordered(&self) -> Vec<SourceConfig> {
        let mut sources = self.source.clone();
        sources.sort_by(|left, right| {
            left.priority
                .cmp(&right.priority)
                .then_with(|| left.name.cmp(&right.name))
        });
        sources
    }
}

fn validate_source_name(name: &str) -> DppResult<()> {
    if name.is_empty() || name.len() > 64 {
        return Err(DppError::SourceInvalid {
            name: name.to_owned(),
            reason: "source name must be 1-64 characters".to_owned(),
        });
    }
    let mut characters = name.chars();
    let Some(first) = characters.next() else {
        unreachable!("non-empty source name");
    };
    if !first.is_ascii_alphanumeric()
        || characters.any(|character| {
            !(character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.'))
        })
    {
        return Err(DppError::SourceInvalid {
            name: name.to_owned(),
            reason: "source name must start with alphanumeric and contain only ASCII letters, digits, '.', '_' or '-'".to_owned(),
        });
    }
    Ok(())
}

fn default_enabled() -> bool {
    true
}

fn default_priority() -> u32 {
    DEFAULT_SOURCE_PRIORITY
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_has_modrinth() {
        let config = SourcesConfig::default_modrinth();
        assert_eq!(config.source.len(), 1);
        assert_eq!(config.source[0].name, "modrinth");
        assert_eq!(config.source[0].kind, SourceType::Modrinth);
        assert!(config.source[0].enabled);
        assert_eq!(config.source[0].priority, DEFAULT_MODRINTH_PRIORITY);
    }

    #[test]
    fn roundtrip_preserves_sources_and_sorts_by_priority() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sources.toml");
        let mut config = SourcesConfig::default_modrinth();
        config
            .add(SourceConfig::new(
                "private",
                SourceType::Static,
                Some("https://example.invalid/index.json".to_owned()),
                20,
                true,
            ))
            .unwrap();
        config.save(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("type = \"static\""));
        assert!(!text.contains("kind ="));
        let loaded = SourcesConfig::load(&path).unwrap();
        assert_eq!(loaded.source.len(), 2);
        assert_eq!(loaded.ordered()[0].name, "modrinth");
        assert_eq!(loaded.ordered()[1].name, "private");
    }

    #[test]
    fn rejects_invalid_and_duplicate_sources() {
        let mut config = SourcesConfig::default_modrinth();
        assert!(matches!(
            config.add(SourceConfig::new(
                "modrinth",
                SourceType::Modrinth,
                None,
                10,
                true
            )),
            Err(DppError::SourceExists(_))
        ));
        assert!(matches!(
            config.add(SourceConfig::new(
                "private",
                SourceType::Static,
                None,
                10,
                true
            )),
            Err(DppError::SourceInvalid { .. })
        ));
        assert!(matches!(
            config.add(SourceConfig::new(
                "bad name",
                SourceType::Modrinth,
                None,
                10,
                true
            )),
            Err(DppError::SourceInvalid { .. })
        ));
    }

    #[test]
    fn remove_requires_existing_name() {
        let mut config = SourcesConfig::default_modrinth();
        assert!(matches!(
            config.remove("missing"),
            Err(DppError::SourceMissing(_))
        ));
        config.remove("modrinth").unwrap();
        assert!(config.source.is_empty());
    }
}
