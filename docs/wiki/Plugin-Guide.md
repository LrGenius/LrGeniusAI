# Plugin Guide

The LrGeniusAI Lightroom Plug-in is the primary frontend for communicating with the AI backend. Through native Lua integrations and Lightroom dialogs, it extends your photography workflow with AI — without freezing the Lightroom interface.

## Main Documentation

For detailed technical usage of the plugin component, please view the [`plugin/README.md`](Dev-Plugin-README).

## All menu items

The everyday actions are under `Library → Plug-in Extras`:

| Menu item | What it does |
|---|---|
| Tag & Describe Photos... | AI metadata generation + search embeddings, faces, optional species ID |
| AI Edit Photos... | Generate and apply Lightroom develop recipes |
| Search Photos... | Semantic free-text photo search |
| Cull Similar Photos... | Burst grouping, ranking, Picks/Alternates/Rejects |
| People... | Browse face clusters, assign names, open person collections |
| Find Similar Photos... | Find near-duplicates, visually similar photos, or photos of the same person |
| Chat with Your Catalog... | Let the AI model find, rate, keyword and collect photos in a chat |

Occasional and maintenance actions are under `Help → Plug-in Extras`:

| Menu item | What it does |
|---|---|
| Custom Fields... | Your own questions about each photo, answered as keywords |
| Learn My Culling Style... | Learn how you cull from photos you flagged yourself |
| Import Metadata from Catalog... | Sync existing Lightroom metadata into backend |
| Restore Saved AI Metadata... | Write AI texts saved in the index back into Lightroom |
| Add Missing Search Previews... | Give photos indexed before previews existed their picture on the browser search page, without re-indexing |
| Save Edits as AI Training Examples... | Feed your own edits to the AI as style reference |
| Deduplicate Keyword Synonyms... | Find and merge near-duplicate keywords in your catalog |

## Core workflows

### Tag & Describe
Passes photos to the AI backend to generate keywords, title, caption, and alt text. Simultaneously creates SigLIP2 semantic embeddings so photos can be found via Search Photos. Optionally detects faces and identifies animal, plant and fungus species on-device (BioCLIP 2), writing the taxonomy to the plugin's metadata fields and, if you ask for it, to a `Species` keyword hierarchy. Configurable scope (selected, current view, entire catalog), metadata toggles, and extra context options (folder name, date, GPS). See [Help: Tag & Describe](Help-Analyze-and-Index).

### AI Edit Photos
Edits each photo and applies the result as ordinary develop settings via the Lightroom SDK. Two editors: the **AI retoucher** has a vision model edit the photo, look at Lightroom's render with its measurements and correct it, with looks, your own instructions and Lightroom's AI masks — and, with five or more training examples, can start from your own style. **My style only** builds the recipe out of your own saved edits, with no language model involved, and needs at least five training examples from *Save Edits as AI Training Examples*. Offers per-photo review and can put the edit on a virtual copy instead of the original. See [Help: AI Edit Photos](Help-AI-Edit).

### Search Photos
Translates a natural language query into vector embeddings and compares them against your indexed photos. Results are placed into a new Lightroom Collection sorted by relevance. See [Help: Search Photos](Help-Advanced-Search).

### Cull Similar Photos
Groups time-adjacent photos into bursts, scores each image (sharpness, face quality, eye openness, blink detection), and creates a timestamped Collection Set with Picks, Alternates, and Reject Candidates. See [Help: Cull Photos](Help-Cull-Photos).

### People & Faces
Lists detected face clusters (persons) with thumbnails and photo counts. Lets you assign names and jump directly to a Lightroom collection per person. **Find Similar Photos**, with *Same person (faces)*, finds other photos of a person in a selected photo. See [Help: People & Faces](Help-People-Faces).

### AI Agents (MCP)
Not a menu item: the agent bridge starts with Lightroom and lets an AI agent connected to LrGeniusAI's MCP endpoint search your catalog and work in Lightroom — find, cull, rate, keyword, collect and edit, each change one Undo step. While an agent works, a progress bar shows what it is doing; its X stops the agent. The switch, the read-only and developer settings, the agent token and one-click setups for Claude Code, Claude Desktop and other apps are in the Plug-in Manager under *AI Agents (MCP)*. See [Help: AI Agents](Help-AI-Agents).

### Find Similar Photos
Finds near-duplicates (perceptual hash) or visually similar photos (CLIP embeddings) for a selected photo. Results go into a new Lightroom collection. See [Help: Find Similar Photos](Help-Find-Similar).

### Keyword Management
- **Deduplicate Keyword Synonyms** — interactive workflow to find and merge near-duplicate catalog keywords.
- **Auto De-Clutter** — runs automatically during indexing to prevent the AI from creating synonym keywords of ones already in your catalog.

See [Help: Keyword Deduplication and De-Clutter](Help-Keyword-Dedup-and-Declutter).

### Metadata Import and Retrieval
- **Import Metadata from Catalog** — syncs your existing Lightroom keyword/title/caption data into the backend before AI generation runs.
- **Restore Saved AI Metadata** — pulls AI-generated metadata back into Lightroom if it was not written during indexing.

### Style Training
**Save Edits as AI Training Examples** reads your current develop settings and stores them on the backend as labeled examples. They are the sole input to AI Edit: the backend matches a photo against them and interpolates their settings into a recipe. Below five examples AI Edit refuses to run. See [Help: Train from Edits](Help-Train-From-Edits).

### Error Management
Batch tasks never fail silently. At the end of a run, a **Task Completion Dialog** aggregates successes and per-photo errors so you can see exactly what failed and why. See [Troubleshooting](Troubleshooting).

## Upgrade: UUID-era databases

If you are upgrading from an older version that stored Lightroom catalog UUIDs as primary IDs,
re-run **Tag & Describe Photos** over the catalog. There is no migration path — the one the
plugin used to offer posted to an endpoint the backend does not serve, and has been removed.
