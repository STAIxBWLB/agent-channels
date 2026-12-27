//! Read-only discovery and isolated recorded comparisons. The catalog contains no runner or credential resolver.
mod catalog;
pub mod compare;
mod config;
pub mod kakao;
pub mod read;
pub mod transport;
pub(crate) mod write;

use crate::Result;
pub use catalog::{Effect, Operation, Origin, Provider, Route};
use config::{Config, Inputs};
pub use config::{Source, Sources};
use serde::Serialize;
use std::{collections::BTreeSet, path::Path};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    MissingConfig,
    InvalidAlias,
    Disabled,
    NotDeclared,
    MissingScope,
    ReadinessUnknown,
    Delegated,
    Unsupported,
    Ready,
}

impl State {
    pub const fn next(self) -> &'static str {
        match self {
            Self::MissingConfig => {
                "Ask the workspace owner to check provider settings and required roots."
            }
            Self::InvalidAlias => {
                "Remove the skill setting or restore the matching io-provider name and catalog aliases."
            }
            Self::Disabled => "Ask the workspace owner whether this provider should be enabled.",
            Self::NotDeclared => "Ask the workspace owner to check the operation in capabilities.",
            Self::MissingScope => {
                "Compare current grants with the listed scopes. Ask the administrator about missing consent."
            }
            Self::ReadinessUnknown => {
                "Verify the active identity, grants and resource access before using the indicated live route."
            }
            Self::Delegated => "Use the designated owner workflow.",
            Self::Unsupported => "Stop. Choose a supported operation from achan io list.",
            Self::Ready => "Use the marked offline copy only.",
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MissingConfig => "missing_config",
            Self::InvalidAlias => "invalid_alias",
            Self::Disabled => "disabled",
            Self::NotDeclared => "not_declared",
            Self::MissingScope => "missing_scope",
            Self::ReadinessUnknown => "readiness_unknown",
            Self::Delegated => "delegated",
            Self::Unsupported => "unsupported",
            Self::Ready => "ready",
        }
    }
}

/// Reports contain catalog literals, counts and decisions only. No original
/// configuration or provider data survives registry construction.
#[derive(Debug, Serialize)]
pub struct OperationReport {
    #[serde(flatten)]
    pub operation: &'static Operation,
    pub state: State,
    /// Separate from the catalog route (provider, delegated or unsupported).
    pub live_route: &'static str,
    pub next: &'static str,
    pub declared: bool,
    pub implemented: bool,
    pub authorized: bool,
    pub runnable: bool,
}

#[derive(Debug, Serialize)]
pub struct ProviderReport {
    pub provider: Provider,
    pub state: State,
    pub sources: Sources,
    pub inbox_channels: usize,
    pub managed_surfaces: usize,
    pub unknown_capabilities: usize,
    pub operations: Vec<OperationReport>,
}

impl ProviderReport {
    fn build(provider: Provider, sources: Sources, inputs: Inputs) -> Self {
        let settings = inputs.settings.as_ref();
        let mut declared = BTreeSet::new();
        let mut unknown_capabilities = 0;
        if let Some(names) = settings.and_then(|s| s.capabilities.as_ref()) {
            for name in names {
                if let Some(op) = provider.resolve(name) {
                    declared.insert(op.name);
                } else {
                    unknown_capabilities += 1;
                }
            }
        }
        let state = match settings {
            _ if inputs.invalid_alias => State::InvalidAlias,
            None => State::MissingConfig,
            Some(s) if !s.enabled => State::Disabled,
            Some(s) if s.capabilities.is_none() => State::MissingConfig,
            Some(_) if declared.is_empty() && unknown_capabilities > 0 => State::Unsupported,
            Some(_) if declared.is_empty() => State::NotDeclared,
            Some(_) => State::ReadinessUnknown,
        };
        let scopes = settings.and_then(|s| s.granted_scopes.as_ref());
        let has_relay = settings
            .and_then(|s| s.relay_root.as_deref())
            .is_some_and(|root| !root.trim().is_empty());

        let operations = provider
            .operations()
            .iter()
            .map(|op| {
                let declared = declared.contains(op.name);
                let missing_scope = scopes.is_some_and(|set| {
                    op.required_scopes.iter().any(|s| !set.contains(*s))
                        || (!op.any_of_scopes.is_empty()
                            && !op.any_of_scopes.iter().any(|s| set.contains(*s)))
                });
                let state = match op.route {
                    _ if matches!(
                        state,
                        State::InvalidAlias | State::MissingConfig | State::Disabled
                    ) =>
                    {
                        state
                    }
                    Route::Unsupported => State::Unsupported,
                    _ if !declared => State::NotDeclared,
                    Route::Delegated => State::Delegated,
                    Route::Provider if op.requires_relay_root && !has_relay => State::MissingConfig,
                    Route::Provider if missing_scope => State::MissingScope,
                    Route::Provider => State::ReadinessUnknown,
                };
                // Discovery has no transport or trusted authorization evidence.
                // A matching scope hint cannot upgrade an operation to runnable.
                let outbound = provider.outbound(op.name);
                OperationReport {
                    operation: op,
                    live_route: if outbound { "tool" } else { "skill" },
                    next: if outbound && state == State::ReadinessUnknown {
                        "Use achan outbox compose and prepare for separate signed approval. Never fall back to a direct command."
                    } else {state.next()},
                    state,
                    declared,
                    implemented: outbound && cfg!(unix),
                    authorized: false,
                    runnable: false,
                }
            })
            .collect::<Vec<_>>();
        // Surface a common blocker in the list view, preserving all reasons
        // on the individual rows when only some operations are affected.
        let mut rows = operations
            .iter()
            .filter(|op| op.declared)
            .map(|op| op.state);
        let state = match rows.next() {
            Some(first) if rows.all(|other| other == first) => first,
            _ => state,
        };
        Self {
            provider,
            state,
            sources,
            inbox_channels: inputs.inbox_channels,
            managed_surfaces: inputs.managed_surfaces,
            unknown_capabilities,
            operations,
        }
    }
}

pub struct Registry {
    reports: Vec<ProviderReport>,
}

impl Registry {
    pub(crate) fn load(root: &Path) -> Result<Self> {
        let config = Config::load(root)?;
        let mut reports = Vec::new();
        for provider in Provider::ALL {
            reports.push(ProviderReport::build(
                provider,
                config.sources,
                config.inputs(provider)?,
            ));
        }
        Ok(Self { reports })
    }

    pub fn describe(&self, provider: Provider) -> &ProviderReport {
        self.reports
            .iter()
            .find(|r| r.provider == provider)
            .expect("registry covers every provider")
    }

    /// Configuration gate for the marked Kakao copy only. Local replay
    /// needs no live credentials and never authorizes a provider operation.
    pub fn replay_state(&self) -> State {
        match self.resolve(Provider::Kakao, "message.scan") {
            Some(op) if op.declared && op.state == State::ReadinessUnknown => State::Ready,
            Some(op) => op.state,
            None => State::Unsupported,
        }
    }

    /// Unrecognized operations are refused before any provider can be selected.
    pub fn resolve(&self, provider: Provider, name: &str) -> Option<&OperationReport> {
        let canonical = provider.resolve(name)?.name;
        self.describe(provider)
            .operations
            .iter()
            .find(|op| op.operation.name == canonical)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Workspace;
    use std::fs;

    fn registry(yaml: &str) -> Registry {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("workspace.config.yaml"), yaml).unwrap();
        Workspace::io_registry(tmp.path()).unwrap()
    }

    #[test]
    fn only_local_aliases_resolve_and_raw_names_never_survive() {
        let r = registry(
            r#"io:
  providers:
    gws:
      enabled: true
      capabilities: [gmail.attachment.download, tasks.write, SYNTHETIC_UNKNOWN]
      aliases: {gmail.attachment.download: gmail.attachment_download}
    kakao:
      enabled: true
      capabilities: [message.send]
      aliases: {message.scan: message.send}
    telegram: {enabled: true, capabilities: [SYNTHETIC_UNKNOWN]}
"#,
        );
        let gws = r.describe(Provider::Gws);
        assert_eq!(gws.unknown_capabilities, 1);
        assert!(
            !serde_json::to_string(gws)
                .unwrap()
                .contains("SYNTHETIC_UNKNOWN")
        );
        assert!(r.resolve(Provider::Gws, "SYNTHETIC_UNKNOWN").is_none());
        let attachment = r
            .resolve(Provider::Gws, "gmail.attachment.download")
            .unwrap();
        assert!(attachment.declared);
        assert_eq!(attachment.operation.name, "gmail.attachment_download");
        assert_eq!(
            r.resolve(Provider::Gws, "tasks.write").unwrap().state,
            State::Delegated
        );
        assert_eq!(
            r.resolve(Provider::Gws, "tasks.create").unwrap().state,
            State::NotDeclared
        );
        assert_eq!(r.describe(Provider::Telegram).state, State::Unsupported);
        assert_eq!(r.describe(Provider::Kakao).state, State::InvalidAlias);
        assert_eq!(
            r.resolve(Provider::Kakao, "message.send").unwrap().state,
            State::InvalidAlias
        );
    }

    #[test]
    fn scopes_are_negative_evidence_only_and_never_cross_resources() {
        for (grants, expected) in [
            ("[]", State::MissingScope),
            ("[Chat.Read]", State::MissingScope),
            ("[ChatMessage.Send]", State::MissingScope),
            ("[Chat.Read, ChatMessage.Send]", State::ReadinessUnknown),
        ] {
            let r = registry(&format!(
                "io:\n  providers:\n    mso:\n      enabled: true\n      capabilities: [teams.chat.send, teams.channel.post]\n      granted_scopes: {grants}\n"
            ));
            let send = r.resolve(Provider::Mso, "teams.chat.send").unwrap();
            assert_eq!(send.state, expected);
            assert!(!send.authorized && !send.runnable);
            assert_eq!(
                r.resolve(Provider::Mso, "teams.channel.post")
                    .unwrap()
                    .state,
                State::Unsupported
            );
        }
    }

    #[test]
    fn channel_skill_mismatch_does_not_widen_provider_authority() {
        let r = registry(
            "io: {providers: {gws: {enabled: true, capabilities: [gmail.read]}}}\ninbox: {channels: {one: {provider: gws, skill: io-telegram}}}",
        );
        assert_eq!(r.describe(Provider::Gws).state, State::InvalidAlias);
        assert_eq!(r.describe(Provider::Telegram).state, State::InvalidAlias);
    }
}
