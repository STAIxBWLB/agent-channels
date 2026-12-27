# Microsoft 365

Use the configured command or m365. For Graph rows use m365 request with the
indicated method and a trusted Microsoft Graph v1.0 URL. Pass values as data.
Single-quote OData URLs in a shell. For a collection request at most 25 rows
where supported, check nextLink, and report partial output. Avoid unbounded
native folder enumeration. The personal drive is under me/drive.
Confirmed scopes come from the catalog command map. Check inferred scopes
locally before seeking consent. A plus requires all listed scopes.
Stop on access denial. Do not request tenant administration or channel bodies.
For v12 lists, `[]` is empty. Hold blank or unreadable output as unknown.
Give `file add` an absolute folder URL. Never substitute `spo file add` or
infer overwrite permission from CLI defaults. Stop on replacement risk.

| Operation | Command or owner | Scope | Basis | Dedupe ID | Page | Stop on |
| --- | --- | --- | --- | --- | --- | --- |
| `mail.search` | `GET me/mailFolders/Inbox/messages?$top=25` | Mail.ReadBasic | confirmed | message | 25 | partial page |
| `mail.read` | `outlook message get --id ID` | Mail.ReadBasic | confirmed | message | 1 | basic fields only |
| `mail.attachment_download` | `GET me/messages/ID/attachments/PART` | Mail.Read | inferred | message + part | 1 | missing bytes |
| `mail.move` | `outlook message move --id ID --targetFolderName NAME` | Mail.ReadWrite | confirmed | operation | 1 | folder missing |
| `mail.draft` | `achan send --external` | Mail.ReadWrite | inferred | draft | 1 | send not approved |
| `mail.category` | `PATCH me/messages/ID` | Mail.ReadWrite | inferred | message + category | 1 | unknown category |
| `mail.send` | `achan send --external` | Mail.Send | confirmed | operation | 1 | unknown receipt |
| `mailbox.settings.read` | `outlook mailbox settings get` | MailboxSettings.Read | confirmed | mailbox | 1 | access denied |
| `mailbox.settings.write` | `outlook mailbox settings set` | MailboxSettings.ReadWrite | confirmed | operation | 1 | invalid settings |
| `calendar.read` | `GET me/events?$top=25` | Calendars.Read | inferred | event | 25 | time zone mismatch |
| `calendar.write` | `delegate calendar sync` | Calendars.ReadWrite | inferred | event | 0 | delegated |
| `onedrive.list` | `GET me/drive/root/children` | Files.Read | inferred | drive + item | 25 | wrong drive |
| `onedrive.search` | `GET me/drive/root/search(q='TERM')` | Files.Read.All | inferred | drive + item | 25 | incomplete index |
| `onedrive.metadata` | `GET me/drive/items/ID` | Files.Read | inferred | drive + item | 1 | access denied |
| `onedrive.download` | `GET me/drive/items/ID/content` | Files.Read | inferred | item + revision | 1 | digest mismatch |
| `onedrive.upload` | `PUT me/drive/root:/PATH:/content` | Files.ReadWrite | inferred | operation | 1 | replacement risk |
| `sharepoint.search` | `search --queryText TERM --scopes driveItem --pageSize 25` | Files.Read.All | inferred | site + item | 25 | incomplete index |
| `sharepoint.list` | `file list --webUrl SITE --folderUrl FOLDER` | Files.Read.All + Sites.Read.All | inferred | site + item | native | site required |
| `sharepoint.metadata` | `GET sites/ID/drive/items/ITEM` | Sites.Read.All | inferred | site + item | 1 | site denied |
| `sharepoint.download` | `spo file get --webUrl SITE --url RELATIVE --asFile --path NEW_FILE` | AllSites.Read or Sites.Read.All | inferred | site + item | 1 | path exists or site denied |
| `sharepoint.upload` | `file add --filePath FILE --folderUrl FOLDER` | Files.ReadWrite.All + Sites.ReadWrite.All | inferred | operation | 1 | folder denied |
| `file.upload` | `file add --filePath FILE --folderUrl FOLDER` | Files.ReadWrite.All + Sites.ReadWrite.All | inferred | operation | 1 | target mismatch |
| `file.share_link` | `POST me/drive/items/ID/createLink` | Files.ReadWrite | inferred | file + grant | 1 | audience mismatch |
| `teams.chat.list` | `teams chat list` | Chat.Read | inferred | chat | native | partial page |
| `teams.chat.read` | `teams chat message list --chatId ID` | ChatMessage.Read | confirmed | chat + message | native | personal only |
| `teams.chat.send` | `achan send --external` | Chat.Read + ChatMessage.Send | confirmed | operation | 1 | unknown result |
| `teams.directory.read` | `teams team list and teams channel list --teamId ID` | Team.ReadBasic.All + Channel.ReadBasic.All | inferred | team + channel | native | membership |
| `teams.channel.list` | `teams channel list --teamId ID` | Channel.ReadBasic.All | inferred | team + channel | native | membership |
| `teams.channel.read` | `stop` | none | unsupported | none | 0 | unsupported |
| `teams.channel.post` | `stop` | none | unsupported | none | 0 | unsupported |
| `onenote.read` | `onenote notebook list or onenote page list` | Notes.Read.All + Sites.Read.All + User.ReadBasic.All + Group.Read.All | confirmed | notebook + page | native | site denied |
| `onenote.write` | `onenote notebook add --name NAME` | Notes.Create + Sites.Read.All + User.ReadBasic.All + Group.Read.All | confirmed | operation | 1 | container denied |
| `tasks.planner.read` | `planner task list --planId ID` | Tasks.Read + GroupMember.Read.All | confirmed | plan + task | native | membership |
| `tasks.planner.write` | `delegate task sync` | Tasks.ReadWrite + GroupMember.Read.All + User.Read | confirmed | plan + task | 0 | delegated |
| `tasks.todo.read` | `todo task list --listId ID` | Tasks.Read | inferred | list + task | native | list denied |
| `tasks.todo.write` | `delegate task sync` | Tasks.ReadWrite | inferred | list + task | 0 | delegated |

Native list commands may have no page flag. Use only bounded inputs, report the returned count and check completeness before staging.
