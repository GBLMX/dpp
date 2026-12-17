use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{DppError, DppResult};
use crate::manifest::{DEFAULT_LOAD_WEIGHT, Dependency};
use crate::pack_format::PackFormat;
use crate::pack_manifest::HostSection;
use crate::pack_meta::{FormatValue, LegacyFormats};

fn default_load_weight() -> u16 {
    DEFAULT_LOAD_WEIGHT
}

/// One package version published by a `static` source index.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StaticIndexPackage {
    pub id: String,
    pub version: String,
    pub url: String,
    pub sha512: String,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mc_versions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_format: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_format: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pack_format: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supported_formats: Option<Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dependencies: BTreeMap<String, Dependency>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub conflicts: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "HostSection::is_empty")]
    pub host: HostSection,
    #[serde(default = "default_load_weight")]
    pub load_weight: u16,
    #[serde(default)]
    pub yanked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
}

impl StaticIndexPackage {
    pub fn validate(&self) -> DppResult<()> {
        if self.id.trim().is_empty() {
            return Err(DppError::StaticIndexInvalid {
                reason: "package id must not be empty".to_owned(),
            });
        }
        if self.version.trim().is_empty() {
            return Err(DppError::StaticIndexInvalid {
                reason: format!("package {} has an empty version", self.id),
            });
        }
        if self.url.trim().is_empty() {
            return Err(DppError::StaticIndexInvalid {
                reason: format!("package {} {} has an empty URL", self.id, self.version),
            });
        }
        if self.size == 0 {
            return Err(DppError::StaticIndexInvalid {
                reason: format!("package {} {} has size 0", self.id, self.version),
            });
        }
        if !valid_sha512(&self.sha512) {
            return Err(DppError::StaticIndexInvalid {
                reason: format!("package {} {} has invalid sha512", self.id, self.version),
            });
        }
        if let Some(value) = &self.pack_format {
            serde_json::from_value::<u32>(value.clone()).map_err(|_| {
                DppError::StaticIndexInvalid {
                    reason: format!(
                        "package {} {} has invalid pack_format",
                        self.id, self.version
                    ),
                }
            })?;
        }
        if let Some(value) = &self.supported_formats {
            serde_json::from_value::<LegacyFormats>(value.clone()).map_err(|_| {
                DppError::StaticIndexInvalid {
                    reason: format!(
                        "package {} {} has invalid supported_formats",
                        self.id, self.version
                    ),
                }
            })?;
        }
        for (field, value) in [
            ("min_format", self.min_format.as_ref()),
            ("max_format", self.max_format.as_ref()),
        ] {
            if let Some(value) = value {
                serde_json::from_value::<FormatValue>(value.clone()).map_err(|_| {
                    DppError::StaticIndexInvalid {
                        reason: format!("package {} {} has invalid {field}", self.id, self.version),
                    }
                })?;
            }
        }
        Ok(())
    }
    pub fn supports_format(&self, target: PackFormat) -> bool {
        if let (Some(min), Some(max)) = (&self.min_format, &self.max_format) {
            let (Ok(min), Ok(max)) = (
                serde_json::from_value::<FormatValue>(min.clone()),
                serde_json::from_value::<FormatValue>(max.clone()),
            ) else {
                return false;
            };
            return min.supports_min(target) && max.supports_max(target);
        }
        if let Some(supported) = &self.supported_formats {
            let Ok(supported) = serde_json::from_value::<LegacyFormats>(supported.clone()) else {
                return false;
            };
            return supported.supports_major(target.major());
        }
        if let Some(pack_format) = &self.pack_format {
            let Ok(major) = serde_json::from_value::<u32>(pack_format.clone()) else {
                return false;
            };
            return target.major() == major;
        }
        false
    }
}

/// Parsed `index.json` for one `static` source.
#[derive(Debug, Clone, PartialEq)]
pub struct StaticIndex {
    pub packages: Vec<StaticIndexPackage>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum StaticIndexWire {
    Array(Vec<StaticIndexPackage>),
    Document { packages: Vec<StaticIndexPackage> },
}

impl StaticIndex {
    pub fn from_json_str(text: &str) -> DppResult<Self> {
        let wire: StaticIndexWire =
            serde_json::from_str(text).map_err(|source| DppError::StaticIndexJson { source })?;
        let packages = match wire {
            StaticIndexWire::Array(packages) => packages,
            StaticIndexWire::Document { packages } => packages,
        };
        let index = Self { packages };
        index.validate()?;
        Ok(index)
    }

    pub fn load(path: &Path) -> DppResult<Self> {
        let text = fs::read_to_string(path).map_err(|source| DppError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_json_str(&text)
    }

    pub fn to_json_pretty(&self) -> DppResult<String> {
        serde_json::to_string_pretty(&self.packages)
            .map_err(|source| DppError::StaticIndexJson { source })
    }

    pub fn validate(&self) -> DppResult<()> {
        let mut seen = BTreeSet::new();
        for package in &self.packages {
            package.validate()?;
            if !seen.insert((package.id.as_str(), package.version.as_str())) {
                return Err(DppError::StaticIndexInvalid {
                    reason: format!("duplicate package entry {} {}", package.id, package.version),
                });
            }
        }
        Ok(())
    }

    pub fn find(&self, id: &str, version: &str) -> Option<&StaticIndexPackage> {
        self.packages
            .iter()
            .find(|package| package.id == id && package.version == version)
    }

    pub fn versions(&self, id: &str) -> Vec<&StaticIndexPackage> {
        self.packages
            .iter()
            .filter(|package| package.id == id)
            .collect()
    }
}

fn valid_sha512(value: &str) -> bool {
    value.len() == 128 && value.chars().all(|character| character.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn package() -> StaticIndexPackage {
        StaticIndexPackage {
            id: "local:demo".to_owned(),
            version: "1.0.0".to_owned(),
            url: "https://example.invalid/demo.zip".to_owned(),
            sha512: "a".repeat(128),
            size: 1234,
            mc_versions: vec!["26.4.1".to_owned()],
            min_format: Some(json!([129, 0])),
            max_format: Some(json!([129, 0])),
            pack_format: None,
            supported_formats: None,
            dependencies: BTreeMap::new(),
            conflicts: BTreeMap::new(),
            host: HostSection::default(),
            load_weight: 10,
            yanked: false,
            published_at: Some("2026-12-01T00:00:00Z".to_owned()),
        }
    }

    #[test]
    fn parses_array_and_document_indexes() {
        let index = StaticIndex {
            packages: vec![package()],
        };
        let text = index.to_json_pretty().unwrap();
        let parsed = StaticIndex::from_json_str(&text).unwrap();
        assert_eq!(parsed, index);

        let document = format!(r#"{{"packages": {text}}}"#);
        let parsed = StaticIndex::from_json_str(&document).unwrap();
        assert_eq!(parsed, index);
    }

    #[test]
    fn rejects_invalid_entries() {
        let mut bad = package();
        bad.sha512 = "abc".to_owned();
        assert!(matches!(
            StaticIndex {
                packages: vec![bad]
            }
            .validate(),
            Err(DppError::StaticIndexInvalid { .. })
        ));

        let mut bad = package();
        bad.min_format = Some(json!("not-a-format"));
        assert!(matches!(
            StaticIndex {
                packages: vec![bad]
            }
            .validate(),
            Err(DppError::StaticIndexInvalid { .. })
        ));

        assert!(matches!(
            StaticIndex {
                packages: vec![package(), package()]
            }
            .validate(),
            Err(DppError::StaticIndexInvalid { .. })
        ));
        assert!(matches!(
            StaticIndex::from_json_str(r#"{"id":"local:demo"}"#),
            Err(DppError::StaticIndexJson { .. })
        ));
    }
}
