# P6-CHANLIST: Where agents answer — channel allow and deny lists and a member limit — **specified — phase 6**

> **Status: specified (2026-11-30).** The owner asked how to limit an agent connected to Mattermost to certain
> channels, and noticed that the shared bot answers anyone who mentions it in ~town-square. Owner (D-534): "We should
> probably have an instance/org/workspace wide allow and deny list of channels"; "for a default member limit, let's go
> with 100 users (but configurable to tighten it at every level)"; "denied channels stay silent"; "start
> implementation as soon as the briefs are written". The spec is `13 §5.15` (normative: where this file and `13`
> differ, `13` wins), C-1223..C-1227, SEC-184, migration `20261201000307`. Briefs: P6-CHL-1..3. FIX-313 (D-535, C-1228)
> makes the "not set up" replies private and runs first.

## What happens today (master 73842009)
- **The bot is in the team's default channels.** The Mattermost connector requires the shared bot to be a team
  member (`20 §credentials.validate`). Mattermost's `JoinUserToTeam` → `JoinDefaultChannels` adds every account,
  bots included, to Town Square and Off-Topic (checked in the upstream server source).
- **A mention in a channel with no binding** (`inbox/message.rs` `route` → `not_set_up`) posts "No agent is set up
  here yet. Ask <owners> to add one…" **publicly**. It does so on every mention, with no throttle, naming the
  owners. FIX-313 fixes this.
- **A channel with a binding** (any workspace owner who is in it can bind): every mention from a person who hasn't
  linked their account gets a private sign-in link and creates a link request. Every linked person without access
  gets a private refusal, creates a pending reach grant and triggers a `reach.decide` card to the owners. A
  space-wide reach grant opens the agent to the whole channel.
- **No rule limits where an agent answers.** Bindings choose which agent answers in a space. Dedicated bots answer
  in any space they are in when mentioned.

## The model (summary of `13 §5.15`)
- **Four levels:** instance, organization, workspace, and (owner, D-536) the agent itself. Each has:
  - a member limit (instance default 100; below that it can only be tightened);
  - per integration, `allow`/`deny` entries naming spaces.
- **`space_open(levels, integration, space)`**, in order:
  1. A DM is open.
  2. A deny at any level closes the space.
  3. Every level with allow entries for that integration must allow the space; group DMs are exempt from this step.
  4. On chat platforms, the member count must not exceed the minimum limit. An unknown count closes the space.
- **The levels that apply:** the agent's (instance, its organization, its workspace, the agent). Before an agent is known: the
  instance and the integration's own organization.
- **A closed space is silent.** In it, nothing is:
  - replied, reacted to or sent privately;
  - turned into a link request, reach grant or owner notice;
  - done by commands (they do nothing);
  - offered for binding, or bound.

  Existing bindings there stay and route nothing. Outbound, the agent cannot send to it, read it or pick it as a
  recipient. The one exception: a turn accepted before the space closed still finishes in its thread.
- **Member counts** come from the connector: `Space.member_count` on events and on `spaces.list` items, plus the
  correlated op `space.info`. Mattermost reads channel stats and caches them for 5 minutes.

## Decisions taken in the spec batch (D-534, owner told, not asked)
| Question | Choice | Why |
|---|---|---|
| DMs and group DMs | DMs are always open. Group DMs get the limit and denies, not allow lists. | A DM is the private door; a group DM can't be named in a picker |
| Unknown member count | Closed (DMs and trackers excepted) | Fail closed: a connector fault must not reopen big channels |
| Issue trackers | Lists apply, the limit doesn't | Their spaces are projects, not rooms |
| Does an allow entry lift the limit? | No | One meaning per entry; lower levels can't loosen the instance |
| Card clicks in a closed space | Still work | They act on work accepted earlier, by authorized clickers |
| Turn in flight when the space closes | Finishes in its thread | It was accepted under the rules |
| Existing binding in a closed space | Stays, routes nothing, shows why | Reopening restores it; nothing is lost |
| Levels before an agent is known | Instance + the integration's own organization | No agent, so no workspace |
| Private channel labels | Shown only to the channel's members, whatever their role (FIX-316, D-539; first written with an exception for instance and organization admins, which widened D-477 and was withdrawn) | SEC-183 (3), D-477 |
| Storage | Table `channel_space_rules`; workspace column; org `settings` JSON; instance setting section `channels` | Follows the BYO posture and outgoing-webhook precedents |

## Lanes
| Brief | What | Depends on | Size |
|---|---|---|---|
| FIX-313 | Private "not set up" replies | — | S |
| P6-CHL-1 | Migration, repo, `space_open`, rule and limit routes, picker, effective rule | — (beside FIX-313) | M |
| P6-CHL-2 | Contract (`member_count`, `space.info`), Mattermost and fake connectors, enforcement everywhere, `closed` on bindings | FIX-313, P6-CHL-1 | M–L |
| P6-CHL-3 | Web: "Where agents answer" panels at four levels, closed spaces in the bind dialog and agent's channels | P6-CHL-1 (API); generated types again after P6-CHL-2 | M |

P6-CHL-1 and P6-CHL-2 need an Opus security review against SEC-184 before merge.
