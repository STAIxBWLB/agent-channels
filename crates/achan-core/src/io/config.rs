//! Only fixed workspace configuration files are inputs. Never follow a path,
//! executable or credential reference supplied by their contents.
use super::Provider;
use crate::{Error, Result, workspace::check_path};
use serde::{Deserialize, Serialize};
use serde_norway::{Mapping, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{ErrorKind, Read},
    path::Path,
};

pub(super) const LIMIT: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy, Serialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Primary,
    Split,
    Absent,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Settings {
    pub enabled: bool,
    pub skill: Option<String>,
    pub relay_root: Option<String>,
    pub capabilities: Option<Vec<String>>,
    pub granted_scopes: Option<BTreeSet<String>>,
    pub aliases: BTreeMap<String, String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Channel {
    provider: String,
    skill: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Managed {
    enabled: Option<bool>,
    mode: Option<String>,
    surfaces: Vec<Surface>,
}

#[derive(Deserialize)]
struct Surface {
    #[serde(default)]
    enabled: bool,
}

pub(super) struct Inputs {
    pub settings: Option<Settings>,
    pub inbox_channels: usize,
    pub managed_surfaces: usize,
    pub invalid_alias: bool,
}

#[derive(Serialize, Debug, Clone, Copy)]
pub struct Sources {
    pub io: Source,
    pub inbox: Source,
    pub channels: Source,
}

fn document(file: &Path) -> Result<Option<Mapping>> {
    check_path(file)?;
    match file.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Ok(meta) if meta.is_file() && meta.len() <= LIMIT => {}
        _ => return Err(Error::Config),
    }
    let mut bytes = Vec::new();
    fs::File::open(file)?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(Error::Config);
    }
    serde_norway::from_slice(&bytes)
        .map(Some)
        .map_err(|_| Error::Config)
}

// A present primary section shadows the entire split section, including
// disabled entries, empty maps and explicit null. No deep merge.
fn section(root: &Path, main: &mut Mapping, name: &str, field: &str) -> Result<(Mapping, Source)> {
    let (section, source) = if let Some(value) = main.remove(name) {
        (value, Source::Primary)
    } else {
        let split = root.join("_meta/config").join(format!("{name}.yaml"));
        match document(&split)?.and_then(|mut doc| doc.remove(name)) {
            Some(value) => (value, Source::Split),
            None => return Ok((Mapping::new(), Source::Absent)),
        }
    };
    fn mapping(value: Value) -> Result<Mapping> {
        match value {
            Value::Mapping(map) => Ok(map),
            Value::Null => Ok(Mapping::new()),
            _ => Err(Error::Config),
        }
    }
    let nested = mapping(section)?.remove(field).unwrap_or(Value::Null);
    Ok((mapping(nested)?, source))
}

pub(super) struct Config {
    providers: Mapping,
    channels: Vec<Channel>,
    managed: Mapping,
    pub sources: Sources,
}

fn decode<T: serde::de::DeserializeOwned>(value: &Value) -> Result<T> {
    T::deserialize(value).map_err(|_| Error::Config)
}

impl Provider {
    pub(super) fn managed_key(self, operation: &str) -> &'static str {
        match self {
            Self::Mso if operation.starts_with("teams.") => "teams",
            _ => self.as_str(),
        }
    }
}

impl Config {
    pub fn load(root: &Path) -> Result<Self> {
        let root = root.canonicalize().map_err(Error::workspace_access)?;
        let mut main =
            document(&root.join("workspace.config.yaml"))?.ok_or(Error::MissingWorkspaceConfig)?;
        let (providers, io) = section(&root, &mut main, "io", "providers")?;
        let (inbox_channels, inbox) = section(&root, &mut main, "inbox", "channels")?;
        let (managed, channels) = section(&root, &mut main, "channels", "managed")?;
        Ok(Self {
            providers,
            channels: inbox_channels.values().map(decode).collect::<Result<_>>()?,
            managed,
            sources: Sources {
                io,
                inbox,
                channels,
            },
        })
    }

    pub(super) fn managed_group<T: serde::de::DeserializeOwned>(
        &self,
        group: &str,
    ) -> Result<Option<T>> {
        self.managed
            .get(group)
            .filter(|v| !v.is_null())
            .map(decode)
            .transpose()
    }

    pub fn inputs(&self, provider: Provider) -> Result<Inputs> {
        let key = provider.as_str();
        let settings: Option<Settings> = self
            .providers
            .get(key)
            .filter(|v| !v.is_null())
            .map(decode)
            .transpose()?;
        let skill = format!("io-{key}");
        let mut invalid_alias = settings.as_ref().is_some_and(|s| {
            s.skill.as_ref().is_some_and(|name| name != &skill)
                || s.aliases.iter().any(|(alias, target)| {
                    !provider
                        .resolve(alias)
                        .is_some_and(|op| op.name == target && op.aliases.contains(&alias.as_str()))
                })
        });
        let mut inbox_channels = 0;
        for channel in &self.channels {
            if channel.provider == key {
                inbox_channels += 1;
                invalid_alias |= channel.skill.as_ref().is_some_and(|name| name != &skill);
            } else if channel.skill.as_ref() == Some(&skill) {
                invalid_alias = true;
            }
        }
        // Discovery counts each group once, regardless of how many operations
        // use it. Google Chat remains visible without selecting it for Drive.
        let mut groups: BTreeSet<_> = provider
            .operations()
            .iter()
            .map(|op| provider.managed_key(op.name))
            .collect();
        if provider == Provider::Gws {
            groups.insert("gchat");
        }
        let mut managed_surfaces = 0;
        for group in groups {
            if let Some(managed) = self.managed_group::<Managed>(group)?
                && managed.enabled != Some(false)
                && managed.mode.as_deref() != Some("disabled")
            {
                managed_surfaces += managed.surfaces.iter().filter(|s| s.enabled).count();
            }
        }
        Ok(Inputs {
            settings,
            inbox_channels,
            managed_surfaces,
            invalid_alias,
        })
    }
}
