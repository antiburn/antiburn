# Bundled desktop promotions

Promotions are bundled content rendered by shared announcement and setup panels.
They are not fetched from a server. An optional YAML `sidebar` block defines a mini panel that opens its enclosing
promotion through the same shared renderer.

## YAML schema version 1

Place each definition at `src/promotions/<folder>/promo.yaml`, with its assets in
that folder. This abbreviated example shows the active Teams promotion:

```yaml
schema_version: 1
id: antiburn-cloud
revision: 1
title: antiburn for teams
local_only: true
analytics:
  campaign: antiburn_cloud

sidebar:
  title: antiburn for teams
  description: Find fixes in your team’s past sessions.
  link_label: See how
  icon: team
  audience:
    type: all

screens:
  announcement:
    eyebrow: antiburn for teams
    title: A time machine for AI.
    description: Solve today's problems using yesterday's sessions.
    primary_action:
      label: Start for free
      type: external
      url: https://dash.antiburn.com/sign-up?case=teams&utm_source=desktop&utm_medium=in_app&utm_campaign=antiburn_cloud&utm_content=start_for_free
    secondary_action:
      label: How it works
      type: external
      url: https://antiburn.com/for/teams/
```

To retire a campaign while keeping its YAML and assets, set
`development_only: true`. Claude Mod uses this flag. To bring it back, remove the flag
and increase `revision` for an updated announcement. Profiles that explicitly hid
the campaign keep that choice.

### Fields and constraints

Unknown keys and duplicate YAML mapping keys are rejected. All text fields must
contain non-whitespace text. Content is plain text, not Markdown or HTML.

| Field                  | Contract                                                                                                                         |
| ---------------------- | -------------------------------------------------------------------------------------------------------------------------------- |
| `schema_version`       | Required; exactly `1`.                                                                                                           |
| `id`                   | Required; lowercase kebab-case, unique across the catalog.                                                                       |
| `revision`             | Required; positive safe integer. Together with `id`, identifies a seen announcement.                                             |
| `title`                | Required; catalog title, separate from each screen's title.                                                                      |
| `development_only`     | Optional boolean. Production builds exclude definitions marked `true`.                                                           |
| `local_only`           | Optional boolean. `true` requires a desktop build without the `cloud` Cargo feature.                                             |
| `analytics`            | Optional mapping with one field, `campaign`. Use `antiburn_cloud` or `claude_mod`. Omit it for no promotion events.              |
| `sidebar`              | Optional sidebar mini panel. Requires `title`, `description`, and `audience`; see the sidebar schema below.                      |
| `screens.announcement` | Required; requires `title` and `description`. Optional `eyebrow`, `media`, `features`, `primary_action`, and `secondary_action`. |
| `screens.setup`        | Optional; requires `title`, `description`, and a `steps` list. Allows `secondary_action`.                                        |
| `features[]`           | Requires `icon`, `title`, and `description`. Icons are `gauge`, `clock`, `file-search`, `folder-check`, or `cloud-check`.        |
| `steps[]`              | Requires `title`; optionally provides either `command` or `description`, never both. Commands are copied, never executed.        |

The schema permits empty feature and step lists. Keep content short and check the
fixed panel at small window sizes; validation does not enforce a copy-length budget.

### Sidebar mini-panel schema

Omit `sidebar` for a promotion with no sidebar entry. Its announcement remains
available to the automatic display flow. When present, `sidebar` accepts only:

| Field         | Contract                                                                                                                                                                                                                                |
| ------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `title`       | Required nonempty plain text for the card heading.                                                                                                                                                                                      |
| `description` | Required nonempty plain text below the heading.                                                                                                                                                                                         |
| `link_label`  | Optional nonempty plain text appended inline with an arrow. Omission hides both.                                                                                                                                                        |
| `badge`       | Optional nonempty plain text, such as `NEW`. Omission hides the badge. Viewing, clicking, and restarting do not remove it.                                                                                                              |
| `icon`        | Optional. Use `megaphone` (default), `team`, `team-avatars`, or a known agent slug such as `claude-code` or `codex`. The validator rejects unknown values. Icon choice does not restrict the audience.                                  |
| `priority`    | Optional safe integer, including negative values. Defaults to `0`; higher values win.                                                                                                                                                   |
| `audience`    | Required mapping: `{ type: all }` or `{ type: detected_agents, agents: [claude-code, codex] }`. Detected-agent lists must be nonempty and use known agent slugs; any matching agent qualifies. The `all` variant accepts no agent list. |

Agent slugs come from `AGENT_SLUGS` in `src/lib/presentation/agents.ts`.
The `icon` field takes a single name. Asset paths and URLs are invalid.
`team` uses the same two-person icon as the team workspace picker.
`team-avatars` shows two bundled portraits of the fictional teammates Sam and Mei.
The launcher does not look up account photos. The portraits come from Pexels
by [Eric Moura](https://www.pexels.com/photo/portrait-of-smiling-man-26222614/)
and [Dziana Hasanbekava](https://www.pexels.com/photo/smiling-asian-woman-looking-at-camera-7626623/).

A vendor-neutral card can omit its icon and badge:

```yaml
sidebar:
  title: A new feature
  description: Discover what is available.
  link_label: Find out more
  priority: 10
  audience:
    type: all
```

This card uses the generic megaphone and qualifies without agent detection.
A vendor icon is also allowed with `type: all`; targeting is independent of artwork.

### Actions

Both announcement action slots and the setup secondary action accept these shapes:

```yaml
# Navigate within this promotion. A setup target requires a setup definition.
type: screen
label: Set up
target: setup # announcement is also supported
```

```yaml
# Open a repository page in the external browser.
type: external
label: Learn more
url: https://github.com/antiburn/antiburn/blob/main/plugins/antiburn/README.md
```

```yaml
# Open the supported app destination.
type: app
label: View usage
target: settings
pane: usage
```

External links must use credential-free HTTPS. The opener allows links under
`https://github.com/antiburn/antiburn/` and the two exact URLs in the Teams
example above. **How it works** opens the
[Teams page](https://antiburn.com/for/teams/) directly.
**Start for free** keeps `case=teams` and sends the same four UTM parameters for every reader.
They identify the Desktop campaign and button. Never append a user, installation,
session or workspace identifier. Update the shared URL validator and native
opener scope together when a destination changes.

### Media

`media` requires `kind`, `src`, and `alt`. `kind` must be `image`. An optional
`light` mapping has its own `kind`, `src`, and optional `poster` and `loop`, and shares the
base `alt` text.

- Images: `.png`, `.jpg`, `.jpeg`, `.webp`, `.gif`, `.svg`. Use an animated WebP
  for a motion asset.
- A `.webp` or a `.gif` also requires `poster`. The name does not show if the
  file holds an animation, so both always supply the still frame that reduced
  motion and a load failure need. Posters must be still PNG, JPEG, GIF, or WebP
  files; the catalog rejects animated or unsupported poster content.
- Optional `loop` contains a separate animated `src` and a positive integer
  `after_ms` that matches the intro's duration. Both sources must be WebP or GIF
  images. Encode the intro to play once and the continuation to loop indefinitely.
  The host preloads the continuation and switches to it after the intro loads
  and the configured delay elapses. The still poster applies to both sources.
- **Video is not supported.** The schema rejects `kind: video`. On Linux,
  WebKitGTK sends `<video>` to the host GStreamer, which needs an audio sink and
  a matching decoder. Both are optional system packages, so a video can crash
  the web process or silently never play. WebKit decodes an animated image in
  its own pipeline, which every build includes.
- Paths start with `./` and stay inside the definition folder. Remote URLs,
  parent traversal, backslashes, query strings, fragments, missing files, and
  symlinks escaping the folder are rejected.

The base media is the dark-mode and legacy fallback. Light mode selects `light`
when present. Theme changes replace the source and poster together and clear any
previous load failure. Window focus changes do not change the source. Reduced
motion shows the poster. A load failure also shows the poster, and a poster that
fails has no further fallback.

An animated image uses its own frame timing and loop count. The host switches
to a separate continuation only when `loop` is configured. A static poster
supplies the reduced-motion and load-failure fallbacks.

The Teams promotion uses light and dark 640 × 300 WebPs and matching PNG
posters, twice the displayed banner size. Keep each animation below 2.5 MB.
Use up to 30 fps for quick movements and 10 fps for the gentle bob during
reading pauses. Refresh the full frame when the glow clears to avoid leaving
blue edges on the cards. Each 13.4-second
loop starts with the machine floating in the center for about 0.7 seconds.
A blue arc connects the machine to each session card as it appears. Both
cards stay open for 2.6 seconds. During the 1.4-second transition, the text
fades as the cards shrink around the moving portraits. The answer fades in
underneath and stays visible for 3.9 seconds before the machine returns to
the center. Matching PNG posters show the two portraits and the answer.

The archived Claude Mod uses label-free animated WebPs and matching PNG posters for both
themes: 800 × 416, 12.5 fps, 160 frames, 12.8 seconds, looping forever. The
encoder drops a frame that repeats the one before it, so a reader reports fewer
stored frames than 160 while the total duration stays 12800 ms. The source
recordings are 50 fps, so every fourth frame is kept.

## Build and runtime flow

1. The Vite catalog reads immediate subfolders in `src/promotions`, sorted by
   folder name, and parses each `promo.yaml`.
2. The validator checks the schema, supported actions, and unique IDs. The
   catalog resolves included assets and imports them as separate hashed files.
3. `virtual:promotions` exports the bundled definitions. The shared host renders
   their content; there is no runtime YAML fetch or command execution.
4. After loading saved history, the session selects the first eligible unseen
   production promotion when the main window is ready, visible, and in the
   foreground. It selects at most one automatic promotion per session instance.
5. Actual presentation saves the ID/revision pair in the desktop settings store.
   Closing the panel ends the opening without advancing to another promotion.

For new users, completing native onboarding starts a persisted local
24-hour delay. Automatic display also requires a later app session. Foreground
return rechecks eligibility. Completed existing profiles without a native timing record are eligible
immediately after readiness checks. The native process records whether onboarding
was already complete at startup; renderer reloads cannot create a later app session. Resetting onboarding starts the delay again.
A revision bump does not bypass this gate.

When Claude Mod is active, the automatic announcement skips it when the local Claude Code plugin
registry records an installation of `antiburn@antiburn`. The desktop checks
the version 2 registry for the active Claude configuration directory
(`CLAUDE_CONFIG_DIR` or `~/.claude`). The sidebar card can open the announcement until the user hides it.

Set `local_only: true` at the top level of `promo.yaml` when a campaign should
appear only in builds without Cloud support. The desktop uses the same build
capability as `AppInfo.cloudEnabled` for the sidebar, automatic announcements,
and manual catalog. A Cloud-enabled build excludes opted-in campaigns regardless
of sign-in or sync settings. The Teams promotion uses this flag. Official Desktop
releases enable Cloud, so the promo appears only in builds compiled without it.

Local state belongs to the app profile:

| Key                                       | Purpose                                                                      |
| ----------------------------------------- | ---------------------------------------------------------------------------- |
| `internal:promotionSeenV1`                | Native list of seen `id@revision` pairs, preserved across app updates.       |
| `internal:retiredPromotionsV1`            | Locally hidden promo IDs, preserved across app updates and revisions.        |
| `antiburn.promotions.pending-seen.v1`     | Locally queued seen revisions. Cleared after the desktop store commits them. |
| `internal:promotionOnboardingCompletedAt` | Native setting recording onboarding completion time for the automatic delay. |
| `antiburn.promotions.launcher-opened.v1`  | Launcher activation history; does not control the NEW badge.                 |

The desktop imports valid pairs, including past revisions and absent campaigns, from the old WebView key
`antiburn.promotions.seen.v1` and clears it after the import commits.

### Sidebar selection and opening

The sidebar shows one eligible card above the usage controls. A definition qualifies when it
has `sidebar` content, is not development-only, its audience matches, and the
reader has not hidden it. The
highest `sidebar.priority` wins; ties use ascending promotion ID, independent of
folder order. A missing or ineligible higher-priority card lets the next eligible
card appear. If none qualify, no card appears. Selection updates from existing
session-count and live-detection subscriptions, without additional scans or
provider refreshes. It does not depend on seen or launcher activation history.

The card opens its enclosing definition's `screens.announcement` by passing that
definition's top-level `id` to `openFromLauncher`. No separate target or React
mapping is needed. Adding the next promo with a higher-priority eligible `sidebar`
block replaces the current card; removing that block reveals the next eligible
card. Keep titles, badge text, and inline labels short and check narrow windows.

The archived Claude Mod definition targets `claude-code`. It uses the same shared
Agents detection: sessions, installation/sign-in, or Claude Desktop. Pi-only
sign-in does not qualify. Agent visibility switches do not hide it. Unknown or
failed detection without other evidence keeps it hidden. For agents without a
provider meter, discovered sessions establish detection.

The card is hidden during onboarding and becomes available immediately after
completion, bypassing the automatic delay for deliberate opens. It keeps the
selected app view. Sidebar priority and audience apply only to the card.

The X appears on hover or keyboard focus within the card. It stays visible on
devices without hover. Hiding a card retires its ID for the local profile from
the sidebar and automatic announcements, including future revisions.

Pointer opening reveals the panel from the bottom-left corner over 180 ms.
Keyboard opening is immediate; reduced motion uses a 100 ms fade. Manual dismissal
restores focus to the launcher. Navigating between screens does not replay the reveal.

## Analytics

The Teams promotion uses `analytics: { campaign: antiburn_cloud }` to opt into
`antiburn.promotion_interaction`. The existing analytics setting and build
configuration apply. Claude Mod retains the registered `claude_mod` value.
Development-only definitions never emit events.

| Label                  | Successful trigger                               |
| ---------------------- | ------------------------------------------------ |
| `announcement_viewed`  | Announcement is actually presented.              |
| `setup_viewed`         | Setup is actually presented.                     |
| `primary_activated`    | Primary action completes.                        |
| `learn_more_activated` | Secondary action completes.                      |
| `command_copied`       | Clipboard write succeeds.                        |
| `dismissed`            | Reader explicitly closes the panel.              |
| `launcher_dismissed`   | A sidebar dismissal is saved for the first time. |

Each label is emitted at most once per opening: up to two screen views and four
action labels. `origin` remains `automatic` or `user` throughout that opening,
including asynchronous actions. Sidebar dismissal carries `user` origin
independently of panel openings. Hidden or blocked screens and failed actions do
not report success. These events measure exposure and setup intent; copying a
command does not prove installation or later use.

Teams uses `announcement_viewed`, `primary_activated` (**Start for free**),
`learn_more_activated` (**How it works**), `dismissed` and `launcher_dismissed`.
The two link events confirm successful browser handoff. Use signup-side
attribution to measure completed registrations separately.

YAML cannot supply arbitrary event names or properties. The payload excludes
promotion IDs, revisions, content, commands, URLs, asset paths, and work data.
Register new campaigns in the schema/type, IPC type, Rust enum and fixed wire
mapping, tests, and measurement documentation together.
See the [measurement contract](../../../docs/analytics-measurement.md#desktop-promotions)
and [analytics architecture](../../../docs/analytics.md).

## Authoring and verification

1. Add a definition and local assets. Use synthetic content for test fixtures.
2. Choose a stable ID. Increment `revision` only when the promotion should
   announce again to users who have already seen it.
3. Run the catalog, session, timing, panel, and media tests from `apps/desktop`:

   ```sh
   node node_modules/vitest/vitest.mjs run tests/promotionCatalog.test.ts src/lib/promotions/PromotionSession.test.ts src/lib/promotions/PromotionTiming.test.ts src/components/promotions/PromotionPanel.test.tsx src/components/promotions/PromotionMedia.test.tsx src/components/promotions/PromotionLauncher.test.tsx
   node node_modules/@playwright/test/cli.js test --config tests/visual/promotions.config.ts
   ```

4. Run the [desktop development checks](../README.md#commands) and inspect
   both themes, hover/focus states, small windows, reduced motion, media errors,
   copy feedback, and external/app destinations.
5. Test-mode Vite configuration generates the dummy via
   `tests/promotionFixture.ts` under ignored `.agent-artifacts/promotions/`.
   Its YAML and assets stay uncommitted and outside production imports.

To repeat automatic display, start with a fresh synthetic browser fixture or an
isolated desktop profile without a seen pair or retirement for that campaign.
Use the synthetic timing fixtures to test onboarding and the 24-hour delay.
The persistent NEW badge needs no reset.

The implementation contracts live in [types](../src/promotions/types.ts),
[validation](../src/promotions/validate.ts), the
[catalog plugin](../scripts/promotionCatalog.ts), and
[session lifecycle](../src/lib/promotions/PromotionSession.ts).
