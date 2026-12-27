//! Closed plans for fixtures and signed external submissions. No command, endpoint or credential
//! can be selected by a request. Rules come from the local operator only.
use super::{Provider, Route};
use crate::delivery::DeliveryError::{self, Unsupported};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Owner {
    Direct,
    Managed,
    Unknown,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Response {
    Success,
    Rejected,
    Deferred,
    Unknown,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Rule {
    provider: String,
    account: String,
    action: String,
    targets: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) bcc: Vec<String>,
    enabled: bool,
    granted: bool,
    #[serde(default)]
    scopes: Vec<String>,
    owner: Owner,
    handoff: bool,
    owner_target: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    verified_queue: bool,
    response: Response,
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Adapter {
    Mail,
    Upload,
    Resource,
    Text,
    Notification,
    Handoff,
}

#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub(crate) struct Plan {
    pub adapter: Adapter,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub verified_queue: bool,
    pub response: Response,
}

impl Rule {
    pub(crate) fn matches(
        &self,
        provider: &str,
        account: &str,
        action: &str,
        recipients: &[String],
    ) -> bool {
        self.provider == provider
            && self.account == account
            && self.action == action
            && self.targets == recipients
    }

    pub(crate) fn plan(
        &self,
        provider: &str,
        account: &str,
        action: &str,
        recipients: &[String],
    ) -> Result<Plan, DeliveryError> {
        use Adapter::*;
        use Provider::*;
        if !self.matches(provider, account, action, recipients) || !self.enabled || !self.granted {
            return Err(Unsupported);
        }
        let provider = Provider::parse(provider).ok_or(Unsupported)?;
        let op = provider
            .resolve(action)
            .filter(|op| op.name == action)
            .ok_or(Unsupported)?;
        let has = |scope: &str| self.scopes.iter().any(|s| s == scope);
        if op.required_scopes.iter().any(|s| !has(s))
            || (!op.any_of_scopes.is_empty() && !op.any_of_scopes.iter().any(|s| has(s)))
        {
            return Err(Unsupported);
        }
        // An exact operator rule is necessary even for catalog extensions.
        // The personal Teams chat grant never covers a channel post.
        let adapter = match (provider, action) {
            (Gws, "gmail.draft" | "gmail.send") | (Mso, "mail.draft" | "mail.send") => Mail,
            (Gws, "drive.upload")
            | (Mso, "file.upload" | "onedrive.upload" | "sharepoint.upload") => Upload,
            (Gws, "gmail.label" | "drive.share_link")
            | (
                Mso,
                "mail.move"
                | "mail.category"
                | "file.share_link"
                | "mailbox.settings.write"
                | "onenote.write",
            ) => Resource,
            (
                Gws,
                "tasks.create"
                | "tasks.update"
                | "tasks.complete"
                | "calendar.event.create"
                | "calendar.event.update",
            ) => {
                if self.owner == Owner::Managed {
                    Handoff
                } else {
                    Resource
                }
            }
            (Gws, "tasks.write" | "calendar.write")
            | (Mso, "tasks.planner.write" | "tasks.todo.write" | "calendar.write")
                if op.route == Route::Delegated =>
            {
                Handoff
            }
            (Mso, "teams.channel.post") if has("ChannelMessage.Send") => Text,
            (Mso, "teams.chat.send") | (Telegram | Kakao, "message.send") => Text,
            (Telegram, "bot.notify") if self.owner_target.as_ref() == recipients.first() => {
                Notification
            }
            _ => return Err(Unsupported),
        };
        if (adapter != Mail && recipients.len() != 1)
            || (adapter == Handoff && (self.owner != Owner::Managed || !self.handoff))
            || (adapter != Handoff && (self.owner != Owner::Direct || self.handoff))
            || (adapter != Notification && self.owner_target.is_some())
        {
            return Err(Unsupported);
        }
        if self.verified_queue
            && (provider != Kakao || adapter != Text || self.response != Response::Success)
        {
            return Err(Unsupported);
        }
        Ok(Plan {
            verified_queue: self.verified_queue,
            adapter,
            response: self.response,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::Effect;

    #[test]
    fn channel_posts_require_a_channel_specific_grant() {
        let mut rule: Rule = serde_json::from_str(include_str!(
            "../../../../tests/fixtures/io/write/channel.json"
        ))
        .unwrap();
        let plan = |r: &Rule| {
            r.plan(
                "mso",
                "fixture",
                "teams.channel.post",
                &["team-a/channel-a".into()],
            )
        };
        assert_eq!(plan(&rule).unwrap().adapter, Adapter::Text);
        rule.scopes = vec!["Chat.Read".into(), "ChatMessage.Send".into()];
        assert_eq!(plan(&rule), Err(Unsupported));
    }

    #[test]
    fn only_named_mutations_have_fake_routes() {
        for provider in Provider::ALL {
            for op in provider.operations() {
                let managed = op.route == Route::Delegated;
                let mut rule = Rule {
                    provider: provider.as_str().into(),
                    account: "fixture".into(),
                    action: op.name.into(),
                    targets: vec!["target".into()],
                    bcc: vec![],
                    enabled: true,
                    granted: true,
                    owner: if managed {
                        Owner::Managed
                    } else {
                        Owner::Direct
                    },
                    handoff: managed,
                    scopes: op.required_scopes.iter().map(|s| s.to_string()).collect(),
                    verified_queue: false,
                    owner_target: (op.name == "bot.notify").then(|| "target".into()),
                    response: Response::Success,
                };
                if op.name == "teams.channel.post" {
                    rule.scopes.push("ChannelMessage.Send".into());
                }
                let plan = |r: &Rule| r.plan(provider.as_str(), "fixture", op.name, &r.targets);
                let allowed = matches!(op.effect, Effect::Write | Effect::Send | Effect::Notify)
                    && !matches!(op.name, "attachment.send" | "local.notify");
                assert_eq!(plan(&rule).is_ok(), allowed, "{}", op.name);
                rule.granted = false;
                assert_eq!(plan(&rule), Err(Unsupported));
            }
        }
    }
}
