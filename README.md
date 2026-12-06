<p align="center">
  <img src="docs/design/readme/banner.svg" alt="Aurora: build, run, collaborate" width="100%">
</p>

<p align="center">
  <b>AI agents that work in your team, each with its own computer and none of your keys.</b>
</p>

Aurora is a self-hosted platform for running AI agents as members of a team. Each agent has its own
identity, its own sandboxed computer, and access to exactly the apps and accounts someone gave it. It
never holds a real credential: everything it sends goes through a gateway that knows which agent is
asking, checks your rules, asks a person when the rules say so, and only then adds the credential.

People work with agents where they already work: in a web dashboard, in Mattermost, or by mentioning
the agent on a GitLab merge request or a Jira issue.

## The idea in one picture

An agent is only useful when it can act: open a merge request, file a ticket, book a room, query
production metrics. That normally means handing a language model real tokens and hoping no web page or
ticket it reads talks it into misusing them. Aurora takes the tokens out of the agent's reach instead.

<p align="center">
  <img src="docs/design/readme/how-it-works.svg" alt="Six steps: 1, the agent sends a request without the key. 2, the gateway asks a person when the rules say so. 3, the person answers. 4, the gateway reads the real credential. 5, it sends the request with the key. 6, the answer goes back to the agent." width="100%">
</p>

The agent's computer has one route to the network, the gateway, and the network enforces that, not the
agent's instructions. A prompt injection can make an agent ask for something. It cannot make the agent
reveal a token it never had, and it cannot make the gateway skip the rules.

## Why it is worth a look

- **Credentials stay out of the agent.** The sandbox holds placeholders. The real token is read from
  the secret store only after a request has passed the rules, and a blocked or unanswered request never
  causes one to be decrypted.
- **A person decides at the moment it matters.** For each agent and account you choose what is allowed,
  what is blocked and what asks first. The question arrives in the chat thread where the work is
  happening, in the dashboard or as a push notification, and it says what the request will do: for a
  GitLab commit, each file, the branch and the whole message. A long wait can be parked, so
  nothing is held open: the agent is told to stop, and carries on when the answer comes.
- **Agents are teammates, not a chat box.** An agent has a name, a memory, skills, schedules and
  webhooks. It can have its own bot in Mattermost and its own GitLab or Jira account: mention it on a
  merge request and it answers in that discussion. Agents can hand work to each other, also across
  organizations.
- **Each agent has a real computer.** A sandbox with a home directory that is kept, running the coding
  agent you choose: Claude Code, Codex, Pi, goose or OpenCode. You can open a terminal in it from the
  browser, SSH into it, browse its files and preview a web app it started. It is parked when idle and
  woken by the next message.
- **Your own agents fit too.** An agent that runs on a laptop or in CI sends its traffic through the
  same gateway (`aurora run --agent <name> -- your-command`) and gets the same rules, approvals and audit trail.
- **Apps are packages, not core code.** An app (GitLab, Microsoft 365, Grafana…) is a signed,
  declarative package: its hosts, how its credential is added, its permissions and what its approvals
  show. Optional code runs as sandboxed WebAssembly. An upgrade that would widen what an app can do
  waits for an administrator. The core has no app-specific and no chat-platform-specific code.
- **Made for an organization.** Sign-in is OIDC, with SCIM for directory sync. Organizations contain
  workspaces; limits set for the whole instance, an organization or a workspace can only be tightened
  further down. Administrators decide which model accounts may be used, and an audit log records who
  changed what.
- **Small to operate.** Rust services and one PostgreSQL, which is also the work queue and the event
  bus. No Redis or message broker is needed. One Helm chart for production, and the same chart on a
  local kind cluster for development.
- **A security model you can check.** [`docs/17-security.md`](docs/17-security.md) is a numbered list
  of some 200 invariants, and [`docs/tests/security-coverage.md`](docs/tests/security-coverage.md)
  tracks which test proves each one.

## What people do with it

Three agents from the [template repository](https://github.com/alexiri/aurora-agents) show the range.
A template is a ready-made agent (instructions, skills, memories, automations and the apps it needs)
that an administrator reviews and approves before anyone can use it.

| Agent | What it does |
|---|---|
| **NightManager** | Watches a service through Grafana, writes situation reports with the evidence, and files a Jira ticket when something needs doing. |
| **The Fixer** | Takes tickets marked ready, makes the fix in your configuration repositories and opens a draft merge request. |
| **The Inspector** | Reviews merge requests when asked on GitLab, against your team's written standards, and comments a verdict with evidence. |

Every new workspace also starts with a general-purpose agent, **Daneel**, ready to chat.

Each of them asks before it changes something, in the chat where the work is happening:

<p align="center">
  <a href="docs/design/readme/mattermost-room.png"><img src="docs/design/readme/mattermost-room.png" alt="In Mattermost, Daneel is asked for a room in building 31 and asks for approval to book 31/S-023; the card lists the room, the start and end, and the reason, with Allow once and Block." width="32%"></a>
  <a href="docs/design/readme/mattermost-merge-request.png"><img src="docs/design/readme/mattermost-merge-request.png" alt="In Mattermost, The Fixer asks for approval to create a merge request; the card lists the project, the title and the two branches, with Allow once and Block." width="32%"></a>
  <a href="docs/design/readme/mattermost-jira.png"><img src="docs/design/readme/mattermost-jira.png" alt="In Mattermost, NightManager reports a growing batch queue and asks for approval to create a Jira issue; the card lists the project, the type, the summary and the description, with Allow once and Block." width="32%"></a>
</p>
<p align="center">
  <sub>Daneel books a meeting room, The Fixer opens a merge request, NightManager files a Jira issue. Example data; click a picture to see it full size.</sub>
</p>

## What is in the box

| Area | What you get |
|---|---|
| **Where people meet agents** | Web dashboard (chat, approvals, files, terminal, usage), Mattermost, GitLab and Jira Data Center mentions, browser push notifications, a CLI and an HTTP API |
| **What an agent has** | A sandbox and a home, one of five coding agents, memory (with entries people can lock), skills and git skill libraries, schedules, webhooks, watches on background programs, links to other agents |
| **Apps** | GitLab, GitHub (also Enterprise Server), Jira and Confluence Cloud, Jira Data Center, Microsoft 365, Gmail, Google Calendar and Drive, Notion, Linear, Sentry, Grafana, PostgreSQL, AWS, CalDAV and ICS calendars, Indico, outgoing webhooks. Others come from [add-on repositories](docs/22-addon-repos.md) or your own [packages](docs/09-app-plugins.md) |
| **Models** | LiteLLM, Anthropic, OpenAI, Azure OpenAI, Amazon Bedrock, Google Vertex and OpenAI-compatible endpoints. An agent's large, medium and small models can come from different keys |
| **For administrators** | Roles, rules and approvals, model and egress governance, audit log, freeze, retention, usage, agent templates from git repositories, a list of the tool problems agents report |
| **For operators** | Helm chart, podman or Kubernetes sandboxes, secrets encrypted in Postgres or kept in HashiCorp Vault, key rotation, metrics and OpenTelemetry traces, [operator guide](docs/operator/README.md) |

## Architecture

<p align="center">
  <img src="docs/design/readme/architecture.svg" alt="Aurora's components in three planes, with the path of one chat message numbered 1 to 6 as listed below." width="100%">
</p>

Follow one message, for example someone writing to an agent in Mattermost:

1. The platform's **connector** receives the message. A connector is a separate service that
   translates one chat platform or tracker; it cannot act as a user or authorize anything.
2. The connector hands the **API server** a neutral event. The API works out which agent is meant and
   who is speaking, checks that this person may talk to it, and records the work in PostgreSQL.
3. A **runner** asks the API for work. Runners and connectors always call the API, never the other way
   round, so they can sit in another cluster or network.
4. The runner wakes the agent's **sandbox**. Inside it, Aurora's supervisor runs the turn on the coding
   agent and gives it its memory, skills and tools.
5. Everything the coding agent sends out, to the model and to apps, goes to the **gateway**.
6. The gateway applies the steps in the first picture and forwards the request.

The answer travels back the same way and appears in the thread, and live in the dashboard.

A few properties follow from this layout:

- **The gateway does not wait for the API.** It reads its configuration from PostgreSQL and caches it
  briefly, so the API is never on the path of an agent's request. If the database is unreachable it
  keeps serving what it already knows for a short time and refuses everything else.
- **Untrusted code is boxed in three places.** The agent runs in its sandbox. App hooks run in the hook
  host as WebAssembly, with no database, no keys and only the hosts their package was approved for.
  Connectors see only their own platform's credentials.
- **One rule engine.** The API and the gateway link the same Rust crate, so what the dashboard says a
  rule does is what the gateway does.
- **It scales sideways.** The API, gateway, hook host, runners and connectors can each run as several
  replicas, because shared state, including approvals in flight, is in PostgreSQL.

More: [architecture](docs/01-architecture.md), [gateway](docs/06-gateway.md),
[rules and approvals](docs/07-policy-approvals.md), [sandboxes](docs/11-runner-sandboxes.md).

## Try it

The whole platform runs on your machine in a local Kubernetes cluster, built from your checkout, with
a mock model so you need no API key. You need `podman` (rootless), `kind` 0.30 or newer, `kubectl`,
`helm` 3, `just` and about 15 GB of free disk. Rust and Node are not needed on the host.

```sh
just kind-up --llm-mock --connector-fake   # first run takes about 20–25 min
```

1. Open **http://localhost:4000**, click **Development sign-in** and pick a user. Your first sign-in
   creates your organization, a workspace and the default agent, **Daneel**.
2. **Credentials → LLM keys**: name it, choose the endpoint **LiteLLM (VidaiMock, dev only)** and paste
   the dev key `sk-aurora-mock-dev`. Click **Add LLM key**.
3. **Agents → Daneel → Access**: tick **Grant** next to your key.
4. **Chat**: send `hello`. The first message starts a sandbox and the Claude Code CLI (under a minute).
   The answer is **pong**, the mock's scripted reply, which went chat → API → runner → sandbox →
   gateway → LiteLLM → mock and back.
5. **Activity** shows the model call as an allowed request.

[Running Aurora locally](docs/ops/running-locally.md) has the rest: a real model instead of the mock,
an instance administrator, the faster loop with host processes and live reload, and how tests run.
For a real deployment see [Install with Helm](docs/operator/install-helm.md).

## Status

Aurora is young and changes daily. Phases 0 to 5 of the [plan](docs/19-implementation-plan.md) are
built and phase 6 is under way; [`docs/PROGRESS.md`](docs/PROGRESS.md) and
[`docs/FEATURES.md`](docs/FEATURES.md) say what is done, with the evidence. The Mattermost, GitLab and
Jira Data Center integrations are checked against real servers. Slack and Jira Cloud mentions are not
built. There are no versioned releases of the server yet.

## Documentation

| Document | What it covers |
|---|---|
| [Specification](docs/MASTER_SPEC.md) | What Aurora does, in about thirty documents; start with the [overview and glossary](docs/00-overview.md) |
| [Operator guide](docs/operator/README.md) | Install, sign-in, model endpoints, runners, backups, upgrades |
| [Security model](docs/17-security.md) | Threat model and the numbered invariants |
| [App packages](docs/09-app-plugins.md) | Writing and signing an app; [built-in packages](plugins/builtin/README.md) |
| [Connector contract](docs/13-channels-connectors.md) | Adding a chat platform or tracker |
| [Agent templates](docs/25-agent-templates.md) | Publishing ready-made agents from a git repository |
| [Decision log](docs/90-decisions.md) | Why things are the way they are |

## Where it comes from

Aurora was inspired by [OneCLI](https://onecli.sh).

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
