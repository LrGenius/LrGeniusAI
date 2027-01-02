# Plugin README

> Auto-generated from `plugin/README.md`. Do not edit this page manually.

# LrGeniusAI Lightroom Plugin

AI-powered metadata, semantic search, and face workflows for Adobe Lightroom Classic.

---

## What It Does

LrGeniusAI adds a backend-powered AI layer to Lightroom Classic. It helps you:

- Generate metadata (`title`, `caption`, `keywords`, `alt_text`)
- Run semantic search on your catalog
- Detect, cluster, and browse people/faces
- Run image culling on selections or the current view and create result collections for fast review
- Generate and apply Develop edits, optionally trained on your own edits
- Deduplicate and declutter the keywords already in your catalog
- Re-import generated metadata back into Lightroom
- Let AI agents — Claude Code, Claude Desktop, LM Studio, any MCP client — search
  the catalog and work in Lightroom through the agent bridge (`AgentBridge.lua`,
  `AgentCommands.lua`); see `docs/wiki/Help-AI-Agents.md` and read
  `docs/wiki/Disclaimer.md` first
- Chat with the catalog in the browser (*Chat with Your Catalog*, `TaskChat.lua`):
  the model chosen for Tag & Describe — local or cloud, and switchable on the
  chat page — does that same work, asking before it changes anything

The plugin is designed to work with local and cloud providers, while keeping Lightroom as your main workspace.

---

## Core Features

### Tag & Describe

- Batch-process selected, visible, all, or missing photos
- Generate embeddings for semantic retrieval
- Generate metadata
- A run that keeps existing data can fill in the text fields (title, caption, alt text, keywords)
  that are still empty on photos with some text, after asking (`TextGaps.lua`), and writes to
  Lightroom only what it generated or what is empty there
- Custom fields: the user's own questions with fixed answers, written as keywords. The sets are edited
  on a browser page (`TaskCustomFields.lua`); `CustomFields.lua` works out which keywords an answer
  adds and replaces
- Optional face detection and clustering
- Optional species identification (BioCLIP 2, on-device)
- Every processed photo also gets a small preview (256 px, ~13 KB, stored by the backend beside
  the index) for the browser search page. Photos indexed before previews were stored get theirs
  from *Add Missing Search Previews...* (`TaskFillSearchPreviews.lua`): it asks the backend which
  indexed photos lack one, exports small JPEGs of those in batches, and touches nothing else.
  (Not `requestJpegThumbnail`: Lightroom delivers a few previews and then stops answering.)

### Search Photos

- Semantic search using image/text embeddings
- Metadata field search (`keywords`, `caption`, `title`, `alt_text`)
- Scope search to current selection/view/catalog
- Order or restrict results by aesthetic score and genre; with no search term, list the best photos by score
- *Open in Browser* in the dialog (`TaskSearchBrowser.lua`, pure helpers in `SearchBrowser.lua`) runs the
  same search in the web browser (served by the backend at `/v1/ui/search`) with a preview of
  every result, searching again as the options change. Lightroom keeps a progress bar running
  while it is open, which hands the page the current view and selection and turns the results
  into a collection in rank order

### People Workflows

- Cluster faces into persons
- Choose the face recognizer in Plug-in Manager (*Face recognition*): FaceNet (default) or
  AuraFace (more accurate, ~260 MB download). `PluginInfoDialogSections.switchFaceRecognizer`
  downloads AuraFace when needed and switches via `/v1/faces/recognizer`; names carry over when
  the photos are re-indexed
- Rename persons
- Jump from a person directly to a Lightroom collection
- The People interface opens in your web browser (served by the backend at
  `/v1/ui/people`); Lightroom keeps a progress bar running while it is open,
  which is what turns a selection there into a collection here

### AI Develop Edits

- Edit each photo and apply the result non-destructively, either to the photo
  itself or to a virtual copy
- **AI retoucher**: a vision model edits, Lightroom renders the edit, the model
  looks at the render with its measurements and corrects it, round by round
  (`EditLoop.lua` with the backend's `/v1/edit/sessions`). Looks, your own
  instructions, and Lightroom's AI masks (subject, sky, background, people
  parts, landscape classes; Lightroom Classic 15.3+), applied through
  `applyDevelopSettings` and `updateAISettings`
- **My style only**: no AI model; the backend matches the photo against the
  edits you saved yourself and interpolates theirs. The retoucher can start
  from this blend and only fix what does not suit the frame
- Recipes are constrained to what the frame can take: the backend measures the
  image and caps contrast, clarity, shadow lift and whites accordingly, and
  reports why

### Style Training

- Save your own Develop settings as labeled training examples
- The sole input to *My style only*, which needs at least five of them, and the
  AI retoucher's optional starting point

### Keyword Dedup & Declutter

- Cluster near-duplicate keywords in the catalog and merge them under a chosen
  primary term

### Metadata Sync

- Import existing Lightroom metadata to backend
- Retrieve generated metadata from backend
- Apply validated values back to catalog

---

### Image Culling

- Cull similar photos from **selected photos** or the **current view**
- Group near-duplicates and bursts using backend similarity signals
- Rank photos into:
  - `Picks`
  - `Alternates`
  - `Reject Candidates`
  - optional `Duplicates / Near Duplicates`
- Choose the preset per burst from its genre (`Auto`, the default), so a
  wedding and the football match that afternoon are culled each with its own
- Find the subject of a photo and judge focus on it: a shallow depth of field
  or a pan is not called blurred, focus that landed behind the subject is
  named, and a soft bystander in the background does not reject the keeper
- Judge the moment as well as sharpness: the Sports and Event presets ask
  about action and emotion, keep usable frames ahead of flawed ones, and do not
  count a kiss or a laugh with closed eyes as a blink
- Check focus on the eyes, measured on the full-size original rather than a
  reduced copy: a frame focused on the eyes ranks above one focused on the nose
  or the ear, and a frame whose focus clearly missed the eyes is a reject
  candidate when a sharper frame of the same burst exists
- Read eyes open, half closed or closed, the smile and the gaze of every
  prominent face with Google's MediaPipe face model: one blink spoils a group
  shot, a laugh with the eyes shut is not a blink, and in Portrait and Event the
  broader smile wins between otherwise equal frames
- Nominate a clearly blurred single, or a burst blurred throughout, as reject
  candidates instead of picking it by default
- Detect exposure brackets, focus stacks and panoramas and route them to a
  `Brackets / Stacks / Panoramas (keep all)` collection with ranking switched
  off — every frame of such a set is part of one picture
- Choose how hard to cull (gentle / balanced / strict) without changing preset
- Keep a number or a share of a shoot instead of a pick per burst, every scene
  first, with highlights for a sneak peek
- Learn your own culling style from photos you culled yourself (Learn My
  Culling Style), used only where it agrees with you more often than the
  default ranking
- Write the result as Lightroom flags, star ratings and a purple "look before
  deleting" label, in one undo step, leaving photos you already flagged, rated
  or labelled alone unless you say otherwise
- Create a dedicated Lightroom collection set for each culling run, filled in
  review order (picks best first, rejects worst first), and switch you directly
  to the picks collection for review

---

## Requirements

- Adobe Lightroom Classic (supported by plugin SDK settings)
- LrGeniusAI backend server reachable from Lightroom. Released for **Apple
  silicon macOS** and **64-bit Windows** — there is no Intel Mac or Linux
  build.
- Optional API keys depending on provider:
  - Gemini
  - OpenAI / ChatGPT
  - Anthropic (Claude)
  - an OpenAI-compatible server (OpenRouter, llama.cpp server, LiteLLM, …), if it needs one

---

## Installation

1. Build or download the plugin package.
2. In Lightroom Classic, open `File -> Plug-in Manager`.
3. Click `Add` and select the `LrGeniusAI.lrplugin` folder (in a checkout of
   this repository: `plugin/LrGeniusAI.lrdevplugin`).
4. Configure server URL and provider settings in plugin preferences.

---

## Breaking Change: ID Migration

The plugin/backend use file-based `photo_id` values instead of Lightroom catalog UUIDs as primary IDs.
The stable ID algorithm was updated again to avoid ID changes when metadata is written into files (for example DNG metadata updates).

**There is no migration.** The one the plugin used to offer posted to
`POST /db/migrate-photo-ids`, an endpoint the Rust backend does not serve and
never has, so it could only ever fail. It has been removed rather than left in
place as a button that does nothing.

If you have an indexed backend database from a UUID-era version, run
**Tag & Describe Photos** over the catalog again. Photos that are already
indexed under the current IDs are skipped, so this costs nothing beyond the
photos that genuinely need re-indexing.

### Photo identity cache and Lightroom's Date Edited

Resolving an ID must never call `photo:setPropertyForPlugin` or change other
photo metadata. Lightroom advances `lastEditTime` even for private plugin
metadata writes. This was why automatic claiming could mark an entire catalog
as edited while the user had selected only one photo (#397). Restoring the
previous timestamp is not a supported SDK operation.

`Util.getGlobalPhotoIdForPhoto` now stores one JSON record per Lightroom photo
UUID in **catalog** plugin properties (`photoIdentityV1_<uuid>`). The record
contains the existing backend ID and algorithm, plus size/mtime for partial
hashes. This is persistent bookkeeping, so scans can still write catalog
properties, but never photo properties. UUIDs are cache keys only; the backend
continues to receive the same `meta1:` / `md5p:` IDs.

Existing photo-level caches are migrated lazily without clearing or rewriting
any of their four fields. Catalog records take precedence; `forceRecompute`
updates only the catalog record. Stable metadata IDs survive renames, file
rewrites and restarts. Legacy partial hashes retain their size/mtime validation
when the original is available. Offline photos retain a cached ID, or can get a
stable ID from metadata already in the catalog. Computing a new partial hash
still requires the original file.

Single/batch result lookup, scoped search, unprocessed-photo scans, metadata
import, analysis prefetch, claiming and cleanup all use the shared resolver.
Claiming and cleanup fail before sending their inventory if an ID cannot be
resolved or persisted; cleanup sends the complete inventory in one request,
including an empty inventory. Backend claim errors keep the migration pending.
Scans report identity failures instead of silently losing photos. No backend endpoint or photo-ID algorithm changes are required.

#### Catalog write gates (#506)

Every catalog write the resolver and the claim migration make goes through
`Util.privateCatalogWrite`, which opens `withPrivateWriteAccessDo` with
`Defaults.catalogWriteAccessOptions` (a 60 s timeout) and treats the
`"aborted"` it then returns as a failure. Without a timeout, Lightroom throws
"blocked by another write access call" the moment any other task holds a gate.

- `catalog.hasPrivateWriteAccess` / `hasWriteAccess` are **catalog-wide**: true
  while *any* task holds a gate. They cannot tell a caller it is inside one
  itself, so nothing writes on their strength. A caller that does hold a gate
  passes `insideWriteAccess = true`.
- Whole-catalog and large-selection paths (claim, cleanup inventory,
  unprocessed-photo scan, scoped search) resolve through
  `Util.getGlobalPhotoIdsForPhotos` / `SearchIndexAPI.getPhotoIdsForPhotos`,
  which save new records `Util.PHOTO_IDENTITY_WRITE_CHUNK` (500) per gate
  instead of one gate per photo. The result is all or nothing: no ID is
  returned unless every record it depends on is stored.
- Reading the legacy photo fields is protected: when Lightroom reports them
  "not declared" (the plug-in was disabled and enabled again without a
  restart), the photo reads as having no legacy ID. Any other read failure is
  an error.
- The claim migration's heartbeat logs a failed write and keeps going, and
  the `in_progress` marker is stripped on every exit path, a crashed run
  included. A marker that could not be stripped goes stale after 120 s.

Catalog backups include the new cache. Exporting/importing photos into another
catalog may not transfer catalog plugin properties; there, existing photo-level
IDs or the unchanged metadata algorithm are used. Renamed photos without a
transferred cache retain the cross-catalog limitations described below. Cache
entries are deliberately not pruned when photos disappear; no automatic
identity reset or photo-metadata schema migration runs on upgrade.

This fix prevents future bookkeeping writes. It cannot restore Date Edited
values already changed by an older version. Applying actual metadata, keywords,
culling results or develop edits remains an intentional photo modification.

#### Lightroom smoke check (requires a disposable catalog)

1. Include uncached photos, photos with an older plugin ID, a virtual copy and
   offline originals. Record `getRawMetadata("lastEditTime")` for each photo and
   membership of Date Edited smart collections.
2. Select one photo, start Tag & Describe and allow the automatic claim to
   finish. Only actual result application to selected photos may change Date
   Edited; all other photos must retain their recorded timestamps.
3. Run manual claiming, scoped search, result lookup, “New or unprocessed
   photos”, and cleanup. Verify timestamps and smart collections are unchanged.
4. Restart Lightroom, rename/move a photo, and repeat lookup/claiming. Verify
   the backend IDs and result matching are unchanged. Reconnect offline files
   and verify legacy partial hashes still validate size/mtime.
5. With simulated unavailable catalog write access, verify an identity-save
   failure is reported and no incomplete claiming/cleanup inventory is sent.
   Do not run this on a production catalog.
6. On a large test catalog that has not been claimed yet, run the claim while
   Lightroom writes (an import or a develop sync running). Verify there is no
   "blocked by another write access call" or "must be called from within a
   withWriteAccessDo" error, the claim finishes, `catalogDbMigrations` holds no
   `in_progress` marker afterwards, and the automatic index cleanup logs that
   it skipped while the claim was pending instead of waiting for it (#506).

---

## Cross-Catalog Backend (Soft State) and the Index Cleanup

When using a **shared backend** with multiple Lightroom catalogs, the backend does not delete photo data when a photo is removed from one catalog. Instead it only marks that catalog as no longer “having” that photo (**catalog_ids**). Other catalogs that still have the photo keep seeing it. Only a photo that is in no catalog at all is deleted, 30 days later (see *Index cleanup* below).

### What the plugin does

- Sends a stable **catalog_id** with all index and read requests so the backend can scope data per catalog.
- **Index cleanup**: takes photos deleted from the catalog out of its index — see below.
- **Claim photos**: So that existing indexed photos are visible to this catalog under the new behavior, the plugin runs an automatic one-time “claim” on first use: it tells the backend to add this catalog’s **catalog_id** to all photos that are currently in the catalog. This runs in the background once per catalog with progress and a completion message. It resolves IDs without writing photo metadata.

### Manual “Claim photos for this catalog”

In `Plug-in Manager -> LrGeniusAI -> Advanced: LrGeniusAI service` you can click **Claim photos for this catalog** to:

- Re-run the claim (e.g. after restoring a backup or re-adding many photos).
- Manually fix visibility if automatic claim did not run or failed.

This adds the current catalog’s id to the listed photos on the backend; it does not delete any data.

### Index cleanup (deleted photos)

`IndexCleanup.lua` decides when; the backend does the work (`POST /v1/photos/catalogs/cleanup`,
`lrg_store::cleanup`). The plugin sends every photo ID in the catalog, and the backend:

- **releases** the photos this catalog indexed that are no longer in it. A photo another
  catalog still has stays indexed there;
- stamps a photo left in **no catalog** and keeps its data for **30 days**, so a photo removed by
  mistake and imported again gets its AI data back (it has the same photo ID) instead of being
  indexed from scratch;
- **purges** a photo that has been in no catalog for longer, with its faces and species
  embedding. Training examples are kept.

When it runs:

- on its own, about two minutes after Lightroom starts and then once a day (checked hourly), as
  long as *Remove photos deleted from Lightroom from the search index automatically* is ticked in
  `Plug-in Manager -> LrGeniusAI -> Advanced: LrGeniusAI service` (on by default);
- soon after **Search Photos** or **Find Similar Photos** found matches the catalog no longer
  has — those are deleted photos still in the index (at most every ten minutes);
- when you click **Clean up index now** in the same section. That run reports what it did.

Safeguards:

- The inventory takes cached photo identities as they are, without touching the originals, so
  an offline or changed file keeps its photo indexed. Photos with no identity yet are resolved
  once; if any cannot be, nothing is sent.
- If more than half of what the catalog has indexed (at least 50 photos) would be released, the
  backend changes nothing and the plugin asks first. That is what an inventory under different
  photo IDs looks like — a restored backup, a changed ID setting — and those IDs would never come
  back to stop the purge. The automatic run asks at most once a week.
- An automatic run that fails shows no dialog; it is retried within the hour and its error is
  in the section's status line. A run that changed something shows a short notice.
- An automatic run is skipped while the catalog's one-time claim has not finished: it neither
  starts the claim nor waits for it, and is tried again within the hour. **Clean up index now**
  still starts and waits for it.

---

## Identity Scope Note

The current `photo_id` / hash / derived `canonicalId` strategy is more stable than Lightroom catalog UUIDs, but it is still not guaranteed to be 100% cross-catalog safe in every workflow.

Treat backend identity as best-effort and primarily catalog-scoped for now, especially when:

- the same files exist in multiple Lightroom catalogs
- files were duplicated, re-exported, or rewritten outside Lightroom
- the plugin had to fall back to partial file hashes because stable metadata IDs were unavailable

If strict cross-catalog identity is important for your workflow, plan for re-indexing or migration checks when moving photos between catalogs or restoring older databases.

---

## Configuration (Plugin Manager)

In the plugin settings dialog you can configure:

- Backend server URL, and the **Access token** of a backend on another computer
  or in Docker (`geniusai-server token` prints it there). A backend on this
  computer needs nothing typed: the plugin reads the token from the file the
  backend keeps (`SearchIndexAPI.backendToken`). Kept in `LrPasswords`
  (`Secrets.BACKEND_TOKEN`), shown as dots. See *Access* in
  [Dev: Backend API](https://github.com/LrGenius/LrGeniusAI/wiki/Dev-Backend-API).
- Cloud AI and other servers: the OpenAI, Gemini and Anthropic keys, and an **Other AI server**
  (any OpenAI-compatible server) with an optional key. Ollama and LM Studio have
  no settings: they are found at their default address on this computer, and
  one running elsewhere is the Other AI server.
  The keys are kept in the encrypted password storage Lightroom gives plug-ins
  (`LrPasswords`, see `Secrets.lua`), not in the plug-in prefs, which Lightroom
  writes to disk as plain text.
  The fields show dots, not the key (`f:password_field`, in the onboarding
  wizard as well).
- **AI on this computer (no external app)** — browse, download and select vision
  models the backend runs itself, plus the advanced knobs (context size, photos
  in parallel, layers on the GPU). Which engine backs this section is decided
  by the backend: **MLX** for a backend on this Mac, **llama.cpp** with GGUF
  models for every other one — Windows, or a Docker image
  (`LocalModelCatalog.engineFor`).
  The section reports why it is unavailable when the host cannot use it — a
  source build without the `llamacpp` feature, or a missing MLX helper.
- Export size and quality used for AI processing, photos per export session (indexing exports
  in batches of that size, `Util.exportChunkSize`, so Lightroom frees its memory between them)
- Prompt presets — a preset is the *system* prompt: which expert is looking at
  the photo, which vocabulary they use, how specific they may be, and what they
  must never invent. **Default** (the analytical voice) and **Family &
  Everyday Photos** (who, where, what for, using the names your catalog has on
  the faces) ship alongside genre presets for Wildlife & Nature, Landscape &
  Travel, Architecture & Urban, Events & Weddings, Sports & Action, Street &
  Documentary, Portrait & Studio, Product & Stock, Food & Drink, and Night &
  Astro. All editable; each is offered once, so an edit or a deletion sticks.
  Clearing a preset's text is an edit like any other and is saved — an empty
  preset means "no persona of my own", and the backend's built-in one is used
  for that run. `Default` cannot be deleted, and is put back if an older
  install lost it.
- Download of the models for search, faces and species
- **AI Agents (MCP)** — the agent bridge's switch (on by default; it starts with
  Lightroom and shows a progress bar only while an agent works), whether agents
  may change photos, and developer commands (`.lrdevplugin` installs only; ticking
  the box asks for confirmation). The agent token is kept like the API keys, in
  `LrPasswords` (`Secrets.getMcpToken`), shown as dots, and copied into an AI
  app's setup by one button per app. The first copy shows the agent warning and
  needs *I understand*.
- In-Lightroom tests (`PluginTests.lua`): *Plug-in Manager → Developer tools* (`.lrdevplugin`
  installs only), or headless through the agent bridge (`run_plugin_tests`).

---

## Typical Workflow

1. Run **Tag & Describe Photos**
2. Optionally validate generated metadata
3. Use **Search Photos** to find related images
4. Use **People** and **Find Similar Photos** for portrait-heavy catalogs
5. Run **Cull Similar Photos** on a selection or the current view to create Picks / Alternates / Reject Candidates collections
6. Re-run **Import Metadata from Catalog** if needed for sync

---

## Migration Notes

If you are upgrading from an older version that stored Lightroom catalog UUIDs as primary IDs,
re-run **Tag & Describe Photos** over the catalog. There is no migration path — photos already
indexed under the current IDs are skipped.

API keys from versions that kept them in the plug-in prefs move to the password storage at
every start of Lightroom (`Secrets.migrate`, called from `Init.lua`). A key leaves the prefs only
after the storage has returned it unchanged; one that cannot be moved keeps working from the
prefs, and the Plug-in Manager's status line names it. Going back to an older version loses the
keys for that version, which reads them from the prefs only — enter them again there.

---

## Troubleshooting

- Verify backend connectivity in plugin settings (`backendServerUrl`). A backend on another
  computer receives your cloud API keys over plain HTTP — keep it on a trusted network, never
  reachable from the internet (see the FAQ).
- Check log files from Plugin Manager (`Show logfile` / Copy logfiles to Desktop). *Detailed log*
  there adds every step, in the plugin's log and the backend's (`prefs.detailedLog`, `Log.lua`,
  `SearchIndexAPI.setBackendDetailedLog`).
- If search returns no results, confirm photos were indexed with embeddings.
- If faces are missing, ensure face processing was enabled during indexing.

---

---

## ⚖️ License

The LrGeniusAI plugin is released under the **GNU Affero General Public License v3 (AGPL-3.0)**. 

---

## Documentation

- **Website/Help:** [https://lrgenius.com/help/](https://lrgenius.com/help/) (updated for v2.13.0)
- **GitHub Wiki:** [https://github.com/LrGenius/LrGeniusAI/wiki](https://github.com/LrGenius/LrGeniusAI/wiki)
- **Repository:** [https://github.com/LrGenius/LrGeniusAI](https://github.com/LrGenius/LrGeniusAI)
