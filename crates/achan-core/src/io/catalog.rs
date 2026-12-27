//! Closed operation vocabulary. Skill/config strings are data, never executable plans.
use serde::Serialize;

#[derive(Debug, Copy, Clone, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Gws,
    Mso,
    Telegram,
    Kakao,
}

impl Provider {
    /// Only these named operations may use a provider-send binding.
    pub fn outbound(self, operation: &str) -> bool {
        matches!(
            (self, operation),
            (Self::Gws, "gmail.draft" | "gmail.send")
                | (Self::Mso, "mail.draft" | "mail.send" | "teams.chat.send")
                | (Self::Telegram, "message.send" | "bot.notify")
        )
    }

    pub const ALL: [Self; 4] = [Self::Gws, Self::Mso, Self::Telegram, Self::Kakao];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Gws => "gws",
            Self::Mso => "mso",
            Self::Telegram => "telegram",
            Self::Kakao => "kakao",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str() == name)
    }

    pub const fn operations(self) -> &'static [Operation] {
        match self {
            Self::Gws => GWS,
            Self::Mso => MSO,
            Self::Telegram => TELEGRAM,
            Self::Kakao => KAKAO,
        }
    }

    /// Exact, provider-local lookup. A match never implies permission to run.
    pub fn resolve(self, name: &str) -> Option<&'static Operation> {
        self.operations()
            .iter()
            .find(|op| op.name == name || op.aliases.contains(&name))
    }
}

#[derive(Debug, Copy, Clone, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    Read,
    Import,
    Write,
    Send,
    Notify,
    Reconcile,
}

#[derive(Debug, Copy, Clone, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Skill,
    Extension,
}

#[derive(Debug, Copy, Clone, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Route {
    Provider,
    Delegated,
    Unsupported,
}

/// A minimum scope from the pinned skill map is a denial check only.
/// Empty or inferred requirements are never positive grant evidence.
#[derive(Debug, Serialize)]
pub struct Operation {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub effect: Effect,
    pub origin: Origin,
    pub route: Route,
    pub required_scopes: &'static [&'static str],
    /// If nonempty, at least one of these alternatives must also be present.
    pub any_of_scopes: &'static [&'static str],
    pub inferred_scopes: bool,
    pub requires_relay_root: bool,
}

impl Operation {
    const fn new(name: &'static str, effect: Effect) -> Self {
        Self {
            name,
            aliases: &[],
            effect,
            origin: Origin::Skill,
            route: Route::Provider,
            required_scopes: &[],
            any_of_scopes: &[],
            inferred_scopes: false,
            requires_relay_root: false,
        }
    }

    const fn aliases(mut self, names: &'static [&'static str]) -> Self {
        self.aliases = names;
        self
    }

    const fn extension(mut self) -> Self {
        self.origin = Origin::Extension;
        self
    }

    const fn route(mut self, route: Route) -> Self {
        self.route = route;
        self
    }

    const fn scopes(mut self, scopes: &'static [&'static str]) -> Self {
        self.required_scopes = scopes;
        self
    }

    const fn relay(mut self) -> Self {
        self.requires_relay_root = true;
        self
    }

    const fn inferred_any(mut self, scopes: &'static [&'static str]) -> Self {
        self.inferred_scopes = true;
        self.any_of_scopes = scopes;
        self
    }

    const fn inferred(mut self, scopes: &'static [&'static str]) -> Self {
        self.inferred_scopes = true;
        self.scopes(scopes)
    }
}

use Effect::{Import, Notify, Read, Reconcile, Send, Write};
use Route::{Delegated, Unsupported};

const GWS: &[Operation] = &[
    Operation::new("gmail.search", Read),
    Operation::new("gmail.thread.read", Read),
    Operation::new("gmail.read", Read),
    Operation::new("gmail.attachment_download", Read).aliases(&["gmail.attachment.download"]),
    Operation::new("gmail.draft", Write),
    Operation::new("gmail.send", Send),
    Operation::new("gmail.label", Write).extension(),
    Operation::new("drive.search", Read),
    Operation::new("drive.list", Read).extension(),
    Operation::new("drive.metadata", Read).aliases(&["drive.metadata.read"]),
    Operation::new("drive.download", Read),
    Operation::new("drive.upload", Write),
    Operation::new("drive.share_link", Write).extension(),
    Operation::new("calendar.event.search", Read).aliases(&["calendar.search"]),
    Operation::new("calendar.event.create", Write),
    Operation::new("calendar.event.update", Write),
    Operation::new("tasks.list", Read),
    Operation::new("tasks.create", Write),
    Operation::new("tasks.update", Write),
    Operation::new("tasks.complete", Write),
    // Do not expand a managed synchronization capability into one-off grants.
    Operation::new("calendar.write", Write).route(Delegated),
    Operation::new("tasks.write", Write).route(Delegated),
    Operation::new("people.contacts.read", Read).extension(),
];

const MSO: &[Operation] = &[
    Operation::new("mail.search", Read).scopes(&["Mail.ReadBasic"]),
    Operation::new("mail.read", Read).scopes(&["Mail.ReadBasic"]),
    Operation::new("mail.attachment_download", Read)
        .extension()
        .inferred(&["Mail.Read"]),
    Operation::new("mail.move", Write).scopes(&["Mail.ReadWrite"]),
    Operation::new("mail.draft", Write).inferred(&["Mail.ReadWrite"]),
    Operation::new("mail.category", Write)
        .extension()
        .inferred(&["Mail.ReadWrite"]),
    Operation::new("mail.send", Send).scopes(&["Mail.Send"]),
    Operation::new("mailbox.settings.read", Read).scopes(&["MailboxSettings.Read"]),
    Operation::new("mailbox.settings.write", Write).scopes(&["MailboxSettings.ReadWrite"]),
    Operation::new("calendar.read", Read).inferred(&["Calendars.Read"]),
    Operation::new("calendar.write", Write)
        .route(Delegated)
        .inferred(&["Calendars.ReadWrite"]),
    Operation::new("onedrive.list", Read).inferred(&["Files.Read"]),
    Operation::new("onedrive.search", Read)
        .extension()
        .inferred(&["Files.Read.All"]),
    Operation::new("onedrive.metadata", Read)
        .extension()
        .inferred(&["Files.Read"]),
    Operation::new("onedrive.download", Read).inferred(&["Files.Read"]),
    Operation::new("onedrive.upload", Write).inferred(&["Files.ReadWrite"]),
    Operation::new("sharepoint.search", Read).inferred(&["Files.Read.All"]),
    Operation::new("sharepoint.list", Read)
        .extension()
        .inferred(&["Files.Read.All", "Sites.Read.All"]),
    Operation::new("sharepoint.metadata", Read)
        .extension()
        .inferred(&["Sites.Read.All"]),
    Operation::new("sharepoint.download", Read).inferred_any(&["AllSites.Read", "Sites.Read.All"]),
    Operation::new("sharepoint.upload", Write)
        .inferred(&["Files.ReadWrite.All", "Sites.ReadWrite.All"]),
    Operation::new("file.upload", Write).inferred(&["Files.ReadWrite.All", "Sites.ReadWrite.All"]),
    Operation::new("file.share_link", Write).inferred(&["Files.ReadWrite"]),
    Operation::new("teams.chat.list", Read)
        .extension()
        .inferred(&["Chat.Read"]),
    Operation::new("teams.chat.read", Read).scopes(&["ChatMessage.Read"]),
    Operation::new("teams.chat.send", Send).scopes(&["Chat.Read", "ChatMessage.Send"]),
    Operation::new("teams.directory.read", Read)
        .inferred(&["Team.ReadBasic.All", "Channel.ReadBasic.All"]),
    Operation::new("teams.channel.list", Read)
        .extension()
        .inferred(&["Channel.ReadBasic.All"]),
    // The personal-chat skill explicitly excludes channel bodies.
    Operation::new("teams.channel.read", Read)
        .extension()
        .route(Unsupported),
    Operation::new("teams.channel.post", Send)
        .extension()
        .route(Unsupported),
    Operation::new("onenote.read", Read).scopes(&[
        "Notes.Read.All",
        "Sites.Read.All",
        "User.ReadBasic.All",
        "Group.Read.All",
    ]),
    Operation::new("onenote.write", Write).scopes(&[
        "Notes.Create",
        "Sites.Read.All",
        "User.ReadBasic.All",
        "Group.Read.All",
    ]),
    Operation::new("tasks.planner.read", Read).scopes(&["Tasks.Read", "GroupMember.Read.All"]),
    Operation::new("tasks.planner.write", Write)
        .route(Delegated)
        .scopes(&["Tasks.ReadWrite", "GroupMember.Read.All", "User.Read"]),
    Operation::new("tasks.todo.read", Read).inferred(&["Tasks.Read"]),
    Operation::new("tasks.todo.write", Write)
        .route(Delegated)
        .inferred(&["Tasks.ReadWrite"]),
];

const TELEGRAM: &[Operation] = &[
    Operation::new("message.scan", Read),
    Operation::new("session.read", Read),
    Operation::new("export.import", Import),
    Operation::new("attachment.download", Read),
    Operation::new("bot.notify", Notify),
    Operation::new("message.send", Send).extension(),
];

const KAKAO: &[Operation] = &[
    Operation::new("relay.health", Read)
        .relay()
        .aliases(&["relay.status"]),
    Operation::new("room.list", Read)
        .relay()
        .aliases(&["rooms.list"]),
    Operation::new("message.scan", Read).relay(),
    Operation::new("export.import", Import),
    Operation::new("attachment.reference", Read).relay(),
    Operation::new("message.send", Send).relay(),
    Operation::new("attachment.send", Send).route(Unsupported),
    Operation::new("local.notify", Notify).route(Delegated),
    Operation::new("message.result", Reconcile).relay(),
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn inventory_matches_literal_keys_and_prose_operations() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../../../tests/fixtures/io/inventory.json"))
                .unwrap();
        assert_eq!(fixture.as_object().unwrap().len(), Provider::ALL.len());
        // The fixture captures literal spellings. These contracts also name
        // operations in prose, including the later read and write phases.
        for (provider, skill, extension) in [
            (
                Provider::Gws,
                "gmail.thread.read gmail.draft gmail.send drive.metadata drive.upload calendar.event.search calendar.event.create calendar.event.update tasks.list tasks.create tasks.update tasks.complete",
                "gmail.label drive.list drive.share_link",
            ),
            (
                Provider::Mso,
                "",
                "mail.attachment_download mail.category onedrive.metadata sharepoint.list sharepoint.metadata",
            ),
            (Provider::Telegram, "session.read export.import", ""),
            (
                Provider::Kakao,
                "relay.health room.list attachment.send local.notify message.result",
                "",
            ),
        ] {
            let pinned = &fixture[provider.as_str()];
            for (origin, key, extra) in [
                (Origin::Skill, "skill", skill),
                (Origin::Extension, "extension", extension),
            ] {
                let expected: BTreeSet<_> = pinned[key]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_str().unwrap())
                    .chain(extra.split_whitespace())
                    .collect();
                let actual: BTreeSet<_> = provider
                    .operations()
                    .iter()
                    .filter(|op| op.origin == origin)
                    .map(|op| op.name)
                    .collect();
                assert_eq!(actual, expected, "{provider:?} {key}");
            }
        }
    }

    #[test]
    fn lookup_is_closed_and_unambiguous() {
        for provider in Provider::ALL {
            assert_eq!(Provider::parse(provider.as_str()), Some(provider));
            let mut seen = BTreeSet::new();
            for op in provider.operations() {
                for key in std::iter::once(op.name).chain(op.aliases.iter().copied()) {
                    assert!(seen.insert(key));
                    assert_eq!(provider.resolve(key).unwrap().name, op.name);
                }
            }
            for unknown in [
                "",
                "exec",
                "graph.request",
                "mail.Send",
                "message.scan ",
                " gmail.read",
            ] {
                assert!(provider.resolve(unknown).is_none());
            }
        }
        assert_eq!(Provider::parse("io-gws"), None);
        assert!(Provider::Mso.resolve("gmail.attachment.download").is_none());
        assert_eq!(
            Provider::Gws
                .resolve("gmail.attachment.download")
                .unwrap()
                .name,
            "gmail.attachment_download"
        );
        assert_eq!(
            Provider::Mso.resolve("teams.channel.read").unwrap().route,
            Unsupported
        );
        assert_eq!(
            Provider::Mso.resolve("teams.chat.read").unwrap().route,
            Route::Provider
        );
        assert_eq!(
            Provider::Gws.resolve("tasks.write").unwrap().route,
            Delegated
        );
        for key in ["tasks.create", "tasks.update", "tasks.complete"] {
            assert_eq!(Provider::Gws.resolve(key).unwrap().route, Route::Provider);
        }
    }
}
