//! Local evidence for a marked recording. No grant here enables a live route.
use super::{Error, Result, Source, load_json};
use crate::io::{Effect, Provider, ProviderReport, Route, State, config::Config};
use serde::Deserialize;
use std::{collections::BTreeSet, io::ErrorKind, path::Path};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Grants {
    schema: String,
    grants: Vec<Grant>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    provider: String,
    account: String,
    resource: String,
    team: Option<String>,
    operation: String,
    scopes: BTreeSet<String>,
    #[serde(default)]
    verified: bool,
    #[serde(default)]
    status: Status,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    #[default]
    Active,
    Expired,
    Denied,
}

fn grant(root: &Path, source: &Source) -> Result<Grant> {
    let file = root.join("grants.json");
    if file
        .symlink_metadata()
        .is_err_and(|e| e.kind() == ErrorKind::NotFound)
    {
        return Err(Error::MissingGrant);
    }
    let grants: Grants = load_json(&file)?;
    if grants.schema != "achan-grants/v1" {
        return Err(Error::Invalid);
    }
    let mut matches = grants.grants.into_iter().filter(|g| {
        g.provider == source.provider
            && g.account == source.account
            && g.resource == source.resource
            && g.team == source.team
            && g.operation == source.operation
    });
    let grant = matches.next().ok_or(Error::MissingGrant)?;
    if matches.next().is_some() {
        return Err(Error::Invalid);
    }
    match grant.status {
        Status::Expired => Err(Error::SessionExpired),
        Status::Denied => Err(Error::ResourceDenied),
        Status::Active if !grant.verified => Err(Error::Unverified),
        Status::Active => Ok(grant),
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Id {
    Text(String),
    Signed(i64),
}

impl Id {
    fn matches(&self, resource: &str) -> bool {
        match self {
            Self::Text(s) => s == resource,
            Self::Signed(n) => n.to_string() == resource,
        }
    }
}

#[derive(Deserialize)]
struct Surface {
    id: Option<Id>,
    account: Option<String>,
    #[serde(default)]
    enabled: bool,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Group {
    enabled: Option<bool>,
    mode: Option<String>,
    surfaces: Vec<Surface>,
    exclude_chats: Vec<Id>,
    exclude_teams: Vec<Id>,
}

fn selected(config: &Config, source: &Source) -> Result<()> {
    let group = if source.operation.starts_with("teams.") {
        "teams"
    } else {
        &source.provider
    };
    let group = config
        .managed_group::<Group>(group)
        .map_err(|_| Error::Invalid)?
        .ok_or(Error::Excluded)?;
    let mut matches = group.surfaces.iter().filter(|surface| {
        surface
            .id
            .as_ref()
            .is_some_and(|id| id.matches(&source.resource))
            && surface
                .account
                .as_ref()
                .is_none_or(|a| a == &source.account)
    });
    if group.enabled == Some(false)
        || group.mode.as_deref() == Some("disabled")
        || !matches.next().is_some_and(|surface| surface.enabled)
        || matches.next().is_some()
        || group
            .exclude_chats
            .iter()
            .any(|id| id.matches(&source.resource))
        || group.exclude_teams.iter().any(|id| {
            id.matches(&source.resource)
                || source.team.as_deref().is_some_and(|team| id.matches(team))
        })
    {
        return Err(Error::Excluded);
    }
    Ok(())
}

pub(super) fn authorize(root: &Path, source: &Source, managed: bool) -> Result<()> {
    let provider = Provider::parse(&source.provider)
        .filter(|p| *p != Provider::Kakao)
        .ok_or(Error::Unsupported)?;
    let config = Config::load(root).map_err(|_| Error::Invalid)?;
    let inputs = config.inputs(provider).map_err(|_| Error::Invalid)?;
    // The personal chat skill excludes channel bodies. The fixture adapter
    // requires its own declared operation and channel-specific evidence.
    let extra = match (provider, source.operation.as_str()) {
        (Provider::Mso, "teams.channel.read") => Some("ChannelMessage.Read.All"),
        (Provider::Mso, "mail.read") => Some("Mail.Read"),
        _ => None,
    };
    let scope_denied = inputs
        .settings
        .as_ref()
        .and_then(|s| s.granted_scopes.as_ref())
        .is_some_and(|set| extra.is_some_and(|scope| !set.contains(scope)));
    let report = ProviderReport::build(provider, config.sources, inputs);
    let row = report
        .operations
        .iter()
        .find(|row| row.operation.name == source.operation)
        .ok_or(Error::Unsupported)?;
    let op = row.operation;
    if op.route == Route::Delegated {
        return Err(Error::Delegated);
    }
    if op.effect != Effect::Read && !(provider == Provider::Telegram && op.name == "export.import")
    {
        return Err(Error::Unsupported);
    }
    match row.state {
        State::InvalidAlias => return Err(Error::Invalid),
        State::MissingConfig => return Err(Error::MissingConfig),
        State::Disabled => return Err(Error::Disabled),
        _ if !row.declared => return Err(Error::NotDeclared),
        State::MissingScope => return Err(Error::MissingScope),
        State::Unsupported if op.name == "teams.channel.read" => {}
        State::ReadinessUnknown => {}
        _ => return Err(Error::Unsupported),
    }
    if managed {
        selected(&config, source)?;
    }
    let scopes = grant(root, source)?.scopes;
    if scope_denied
        || extra.is_some_and(|scope| !scopes.contains(scope))
        || op.required_scopes.iter().any(|s| !scopes.contains(*s))
        || (!op.any_of_scopes.is_empty() && !op.any_of_scopes.iter().any(|s| scopes.contains(*s)))
    {
        return Err(Error::MissingScope);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    #[test]
    fn one_verified_grant_must_cover_the_exact_resource_and_operation() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let source: Source = serde_json::from_value(json!({
            "provider":"mso","account":"sample","resource":"channel","team":"team",
            "channel":"mso","key":"channel","operation":"teams.channel.read"
        }))
        .unwrap();
        fs::write(
            root.join("workspace.config.yaml"),
            "io: {providers: {mso: {enabled: true, capabilities: [teams.channel.read]}}}",
        )
        .unwrap();
        let check = |rows| {
            let doc = json!({"schema":"achan-grants/v1","grants":rows});
            fs::write(root.join("grants.json"), doc.to_string()).unwrap();
            authorize(&root, &source, false)
        };
        let valid = json!({
            "provider":"mso","account":"sample","resource":"channel","team":"team",
            "operation":"teams.channel.read","verified":true,"scopes":["ChannelMessage.Read.All"]
        });
        assert_eq!(check(json!([valid])), Ok(()));
        assert_eq!(check(json!([valid, valid])), Err(Error::Invalid));
        for (key, value, reason) in [
            ("provider", json!("gws"), Error::MissingGrant),
            ("team", json!("other-team"), Error::MissingGrant),
            ("account", json!("another"), Error::MissingGrant),
            ("resource", json!("other"), Error::MissingGrant),
            ("operation", json!("teams.chat.read"), Error::MissingGrant),
            ("verified", json!(false), Error::Unverified),
            ("scopes", json!(["ChatMessage.Read"]), Error::MissingScope),
            ("status", json!("expired"), Error::SessionExpired),
            ("status", json!("denied"), Error::ResourceDenied),
        ] {
            let mut grant = valid.clone();
            grant[key] = value;
            assert_eq!(check(json!([grant])), Err(reason), "{key}");
        }
    }

    #[test]
    fn managed_group_selection_agrees_with_discovery_without_cross_grants() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let file = root.join("workspace.config.yaml");
        for (provider, operation, group, other) in [
            ("gws", "drive.download", "gws", "gchat"),
            ("mso", "mail.read", "mso", "teams"),
            ("mso", "teams.chat.read", "teams", "mso"),
        ] {
            let source: Source = serde_json::from_value(json!({
                "key":"sample","channel":provider,"provider":provider,"operation":operation,
                "account":"sample","resource":"shared"
            }))
            .unwrap();
            let active = json!({"surfaces":[{"id":"shared","enabled":true}]});
            for (managed, count, permitted) in [
                (json!({(group):active}), 1, true),
                (json!({}), 0, false),
                (
                    json!({(group):{"enabled":false, "surfaces":active["surfaces"]}}),
                    0,
                    false,
                ),
                (
                    json!({(group):{"mode":"disabled","surfaces":active["surfaces"]}}),
                    0,
                    false,
                ),
                (json!({(other):active}), 1, false),
            ] {
                fs::write(&file, json!({"channels":{"managed":managed}}).to_string()).unwrap();
                let config = Config::load(root).unwrap();
                let input = config.inputs(Provider::parse(provider).unwrap()).unwrap();
                assert_eq!(input.managed_surfaces, count, "{operation}");
                let verdict = if permitted {
                    Ok(())
                } else {
                    Err(Error::Excluded)
                };
                assert_eq!(selected(&config, &source), verdict, "{operation}");
            }
        }
    }

    #[test]
    fn managed_selection_keeps_signed_ids_and_honors_primary_section_precedence() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let split = root.join("_meta/config");
        fs::create_dir_all(&split).unwrap();
        let main = root.join("workspace.config.yaml");
        fs::write(&main, "{}").unwrap();
        fs::write(
            split.join("channels.yaml"),
            "channels: {managed: {telegram: {surfaces: [{id: -42, enabled: true}]}}}",
        )
        .unwrap();
        let mut source: Source = serde_json::from_value(json!({
            "provider":"telegram","account":"sample","resource":"-42",
            "channel":"telegram","key":"room","operation":"session.read"
        }))
        .unwrap();
        let config = Config::load(&root).unwrap();
        assert_eq!(selected(&config, &source), Ok(()));
        source.resource = "42".into();
        assert_eq!(selected(&config, &source), Err(Error::Excluded));
        source.resource = "-42".into();
        fs::write(&main, "channels: {managed: {}}").unwrap();
        assert_eq!(
            selected(&Config::load(&root).unwrap(), &source),
            Err(Error::Excluded)
        );
    }
}
