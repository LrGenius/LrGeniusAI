# Help: Tag & Describe

This is the task that does the actual AI work: it sends your photos to a model,
gets keywords, titles, captions and alt text back, and builds the search index
the other features rely on.

> **Back up your catalog before the first run.** Lightroom counts what this task
> writes as an edit, so every photo it processes gets a new **Edit Date** — even
> with titles, captions and keywords switched off — and the old date cannot be
> set back. See [Before you start](Getting-Started#before-you-start-back-up-your-catalog).

## Start the task

In Lightroom Classic:

- `Library → Plug-in Extras → Tag & Describe Photos...`

The dialog shows what a run needs: which photos, what to do with them, the AI
model, the language, and whether you want to review each photo before saving.
Everything else is behind **Advanced options...**, in four tabs: *Keywords*,
*AI & Prompt*, *Context* and *Saving*. All settings are remembered. A line above
the button says what the run does with photos that already have AI data.

---

## The first dialog

### Scope

- **Selected photos only**
- **Current view** — the folder or collection currently open
- **All photos in catalog**
- **New or unprocessed photos** — only photos that lack data for at least one of
  the tasks you ticked (embeddings, metadata, faces, species). Photos that have
  some text but not all of it count too, if you say so; see
  [Data Handling](#data-handling)

### AI Model

Picks the provider and model. **Language** sets the language of the texts. The
model's own settings are under [Advanced options](#ai-model-settings).

Which providers
appear depends on what is configured in the Plug-in Manager — see
[Choosing an AI Model](Help-Choosing-AI-Model). Entries read
`<provider> · <model>`: *On this Mac* / *On this PC* for the built-in engine,
then Ollama, LM Studio, your [Other AI server](Help-Other-AI-Server), OpenAI,
Google Gemini and Anthropic.

The model you used last stays selected even when it is not offered right now —
Ollama not running, a key removed — marked *(not available now)*; starting the
run then stops with a message saying what to start or fix, instead of quietly
switching to another (possibly paid) provider. If a provider you set up could
not be asked for its models (an Other AI server that cannot be reached, a
rejected key), the reason is shown in red under the list. The model is only
needed for metadata: embeddings, faces and species run without one.

### What to do

- **Let the AI write** — the language model pass, with one checkbox each for
  **Keywords**, **Title**, **Caption** and **Alt Text**; see
  [Keywords, titles, captions, alt text](#keywords-titles-captions-alt-text).
- **Enable smart photo search** — computes the SigLIP embedding that
  [Search Photos](Help-Advanced-Search) and
  [Find Similar](Help-Find-Similar) need. Greyed out until the search model has
  been downloaded in the Plug-in Manager. It also gives each photo an
  **Aesthetic score** (1 to 9, from a model trained to judge how good a photo
  looks) and a **Genre** (landscape, portrait, macro … or *Other*), written to
  those two fields in the Metadata panel. The score needs the *Photo quality
  scoring* model, a separate download in the same **Download AI models**
  button; without it the photos are still indexed and the run says once that
  the scores were skipped. Both are a model's opinion of the picture, not a
  measurement: use the score to sort and compare your own photos, not as a
  verdict.
- **Enable face detection** — detects and embeds faces for
  [People](Help-People-Faces). A photo with faces is also read once more at
  full size, to measure focus on the eyes for
  [culling](Help-Cull-Photos.md#focus-on-the-eyes) and — with the eye and
  expression model downloaded — whether the eyes are open, the smile and the
  gaze; a photo without faces is not.
  Photos whose faces were indexed before that model was on disk are read again the
  next time you run this with face detection on them, and keep the people you named.
- **Identify animal and plant species** — runs BioCLIP 2 and writes a
  taxonomic identification. Greyed out until the models have been downloaded
  in the Plug-in Manager, under *AI on this computer* — one **Download AI
  models** button fetches everything that is missing, so there is nothing to
  pick per feature. Two more options are under *Advanced options → Keywords*:
  - *Only where an animal or plant is detected* (on by default) — checks the
    already-computed search embedding first and skips photos with no organism
    in them. BioCLIP is a large model and most of a general photo library is
    portraits, architecture and landscapes, so leaving this on is typically the
    difference between minutes and hours. Turn it off if you know the selection
    is all wildlife.
  - *Also write the taxonomy as keywords* (off by default) — see below.

### Let me review each photo before saving

Opens a window per photo with what the AI wrote; see
[Saving](#advanced-options-saving).

### A preview for the browser search

Whatever tasks you pick, every photo the run processes also gets a small preview
(256 pixels on the long side, about 13 KB) stored beside the search index, which
[Search Photos ▸ Open in Browser](Help-Advanced-Search#search-in-your-browser) shows for each
result. It is made from the image the run reads anyway, and also when *Keep
existing AI data* skips everything else for a photo. If one cannot be
saved, the completion dialog lists it as a warning; the photo is indexed all the
same.

Photos indexed before previews existed get theirs from **Help ▸ Add Missing
Search Previews...**: choose selected photos, the current
view or the whole catalog, and it adds a preview to every indexed photo that has
none, from a small export of each photo, without analyzing anything again. (A run of Tag & Describe
that processes a photo adds one too, but *New or unprocessed photos* leaves
these photos out, because nothing a search, a cull or a face lookup needs is
missing.)

### Turning off AI metadata makes the rest of the run faster

Unticking **Let the AI write** does more than skip the language model.
With no model in the loop there is nothing that has to see one photo at a time,
so — when *Submit original files* is on in the Plug-in Manager and the backend
runs on this machine — the plugin hands over a group of photos per request and
the backend reads, decodes and measures them across several CPU cores. See
[Performance Tips](Help-Performance-Tips) §5.

That makes "embeddings and faces now, metadata later" a genuinely cheaper way
to work through a large import than doing everything in one pass.

### The Mac stays awake while it runs

On macOS the backend keeps the computer from going to sleep while photos are
being indexed, and for two minutes after the last one, so a long run left alone
overnight keeps going instead of stopping whenever the Mac's energy settings
would put it to sleep. The display can still turn off, and closing the lid still
puts the Mac to sleep. `pmset -g assertions` in Terminal lists it as
"LrGeniusAI is indexing photos". On Windows your power settings apply as usual.

### If a model is not downloaded yet

Pressing **Start** checks that the on-device models the selected tasks need are
actually on disk, and asks before spending the indexing time if one is not:

- **Download now** — starts the download (it reports its own progress) and
  stops this run. Start it again once the download finishes and the photos are
  processed with everything you selected.
- **Continue without it** — indexes anyway. The photos are processed without
  that model's contribution, and the completion dialog reports it as a warning
  naming the **Download AI models** button. Running Tag & Describe over the
  same photos later fills in what was skipped.
- **Cancel** — nothing runs.

Only the models the run actually needs are checked: a search-only run is not
stopped by a missing species model, and tasks that run on an LLM or in the
cloud need nothing downloaded. If the check itself cannot reach the backend the
run proceeds, and any real failure is reported as usual.

---

## Species identification

Everything runs on your machine; nothing is uploaded.

### What gets written

Five fields in the *LrGeniusAI* metadata panel, on every photo that was
checked:

| Field | Example |
|---|---|
| Species (common name) | `Great Tit` |
| Species (scientific name) | `Parus major` |
| Species rank | `species`, `genus`, … or `none` |
| Species confidence | `0.91` |
| Species taxonomy | `Animalia>Chordata>Aves>Passeriformes>Paridae>Parus>Parus major` |

All five are searchable, so you can build a Smart Collection on e.g.
`Species rank` is `species`, or on a family name in `Species taxonomy`.

### Looking the species up on the web

Two more fields — **Species on iNaturalist** and **Species on Wikipedia** —
hold a link, and Lightroom draws them with a button that opens the page in your
browser. iNaturalist is the one to click when you want to check the
identification against photos, range maps and similar-looking species;
Wikipedia is the one for what the organism actually is.

The links point at the taxon's own page, not at a search: the backend resolves
the scientific name against [GBIF](https://www.gbif.org) and
[iNaturalist](https://www.inaturalist.org) — both free, and no account is
needed — and remembers the answer, so each taxon is looked up once per machine
and never again. If the lookup cannot be made (no internet at the time, or a
name neither database carries), the fields hold a search link on the same site
instead, which lands you one click away.

*Look-up links in* picks the Wikipedia edition and the language iNaturalist
reports common names in. **Automatic** follows Lightroom's own interface
language. The identification itself is language-independent — this only changes
which article opens.

Both fields are filled in as photos are analyzed, so photos identified before
this feature existed have them empty; re-running *Tag & Describe* over them,
or *Restore Saved AI Metadata*, fills them in.

### The AI model is told what the classifier found

When species identification and AI metadata run together, the identification
is put into the prompt before the LLM writes anything, and the prompt says to
use it. A general vision model is confident and often wrong about animals and
plants — a photo of two rabbits came back titled *"Sheep in Green Pasture"*
while the species field on the same photo read *European Rabbit* — and BioCLIP
is a specialist trained on the tree of life, so where the two disagree the
classifier wins.

A coarse answer is passed on as a limit rather than a name: told *family:
Leporidae*, the model is asked to stay at that level instead of inventing a
species. Photos with no identification are unaffected, and a photo identified
by an earlier run contributes its stored answer to a later metadata-only run.

This needs no separate switch — ticking *Identify animal and plant species*
is what turns it on.

### Why the answer is sometimes just "Aves"

The model reports the **deepest rank it is actually confident about**. A clear
frame of a garden bird gets a species; a distant silhouette gets an order or a
class. That is deliberate — a coarse answer that is right is more useful than a
binomial that is wrong, and the two are easy to tell apart because the rank is
written alongside the name.

Photos where nothing cleared the confidence floor (including everything the
pre-filter skipped) get `Species rank = none` and empty name fields. They still
count as checked and are not re-examined on the next run.

### Common names are not always in English

The common name comes from GBIF's vernacular-name data, which has no reliable
per-language coverage. Where no English name exists, whatever language GBIF
lists first is used — so a run over European wildlife will produce Swedish and
Danish names among the English ones (`honungslök` for *Allium siculum*,
`Almindelig kuglebærerflue` for a fly). This is upstream data, not a setting.

**The scientific name is always correct and always present**, so use *Species
(scientific name)* when you need something dependable, and treat *Species
(common name)* as a convenience. The keyword branch below has the same
property: the leaf uses the common name when there is one, with the scientific
name attached as a synonym, so a search for the binomial always finds the photo.

### Keywords

With *Also write the taxonomy as keywords* on, the identification is
additionally written as a keyword hierarchy under a **`Species`** root,
separate from the `LrGeniusAI` root the AI keywords use:

```
Species > Animalia > Chordata > Aves > Passeriformes > Paridae > Parus > Great Tit
```

Only the leaf is marked for export, so a JPEG exported from Lightroom carries
`Great Tit` in its IPTC keywords and not the six ranks above it. The scientific
name is stored as a keyword synonym, so searching for `Parus major` finds the
photo too.

This is off by default because it changes your catalog's keyword tree and
travels with exported files, while the metadata fields stay inside the catalog.
The fields are written either way.

### Coverage

The bundled model covers the taxa a photographer is realistically pointing a
camera at — birds, mammals, insects, reptiles, amphibians, fish, flowering
plants, conifers, ferns, mushrooms — rather than all 867,000 taxa BioCLIP knows,
which would be a multi-gigabyte download. Outside that set the model does not
say "unknown"; it picks the closest thing it does know. The confidence floor is
what keeps those cases at a coarse rank instead of a confidently wrong species.

---

## Keywords, titles, captions, alt text

One checkbox each in the first dialog, under **Let the AI write**.

**Caption** and **Alt Text** are two separate texts, each written into its own
Lightroom field (*Caption* and *Alt Text* in the Metadata panel). The caption
is what someone reads next to the photo. The alt text stands in for the photo
for someone who cannot see it: it describes what is in the frame, where things
are and how they relate. A screen reader reads both, so with both boxes ticked
the model is asked not to repeat the caption in the alt text. Each one costs
the model its own text, so leave the alt text off if you do not need it.

---

## Advanced options: Keywords

### Custom fields

A custom field is a question of your own about every photo, with the answers
you allow: which of nine genres it belongs to, which team is playing, the
number on a player's shirt, the kind of room. The answer is written as a
keyword, so you can filter and build smart collections on it.

**Set the fields up.** Click *Edit...* next to **Custom fields**, or choose
*Help → Plug-in Extras → Custom Fields...*. The page opens in your browser.
Fields are kept in sets, such as one for travel and one for sports; start from
a template or from an empty set, and press **Save**. Each field has:

- **A name and an instruction**: what the AI should look at.
- **The kind of answer**: *one value of a list*, *several values of a list*, or
  *short text or number*, for things that are read off the photo.
- **The values**, each with an optional explanation of when it applies. Two
  values that are easily confused, such as "People" and "Portraits", need one.
  You can paste a list, one value per line. Untick **Keyword** for an answer
  you do not want on your photos, such as "Nobody".
- **May stay empty**: the AI may say that nothing fits. Without it, it has to
  pick a value for every photo, even where none is right.
- **Keywords under**: the parent keyword. Empty means the name of the field.

**Use them.** Choose the set next to **Custom fields** and start the run. If
you added a set while the dialog was open, press *Reload* first. To ask only
your own questions, untick Keywords, Title, Caption and Alt Text. Photos that
already have text are included; a photo is asked again only when it has no
valid answer yet, or with *Create everything again*.

**What is written.** The answer goes to *parent keyword > value*, under the
top-level keyword if you use one. A new answer replaces the one LrGeniusAI
wrote before. If you replaced it with another value of the list yourself, yours
stays, and a field with one value then writes nothing beside it. An answer that is not on your list is
never written: the run reports it and the earlier keyword stays. When you
rename the parent keyword, keywords already written stay where they are.

The AI sees a reduced version of the photo, so small numbers far away may be
unreadable. Try a set on a few photos before a large run. Each field and value
also makes the request longer; a set can have 20 fields, a list 100 values.

### Hierarchy & Language

- **Keyword Hierarchy → Enable** — produces category-based keywords instead of
  a flat list. *Edit categories* opens the category editor. A keyword that
  belongs to none of the categories goes under **Unsorted**, which is always
  offered next to your own categories. If a lot collects there, a category is
  missing from the list.
- **Use existing catalog structure** — takes the categories from the keyword
  hierarchy already in your catalog rather than the built-in list. Be careful
  with large or messy hierarchies: everything you have gets offered to the
  model. Three branches are not offered: the *Species* branch the species model
  writes, *Unsorted*, and the top-level keywords LrGeniusAI files its keywords under —
  the categories inside those are offered as categories of their own, so new
  keywords land next to the existing ones instead of in a second
  "LrGeniusAI" inside the first.
- **Top-level Keyword** — nests everything generated under one keyword of your
  choosing, so AI keywords stay separable from your own. Its drop-down menu
  offers the ones you used recently, then the other top-level keywords
  LrGeniusAI knows about; *Restore Saved AI Metadata* shares the same list.
- **Bilingual Keywords** — additionally produces keywords in a second language.
- **Keyword aliases** — reuses keywords already in your catalog instead of
  creating near-duplicates ("bicycle" vs "bike"): the model names synonyms for
  each keyword, and a keyword whose name or synonym is already in the catalog
  is reused when it is written. See
  [Keyword Dedup & Declutter](Help-Keyword-Dedup-and-Declutter).
- **Catalog vocabulary** — sends up to 500 of your catalog's most-used
  keywords with every photo, asking the model to prefer them over inventing
  near-synonyms. This is separate from *Keyword aliases*, which only acts on
  what the model returns. *Automatic* sends it to cloud models and to an
  *Other AI server*, but not to models on this computer (On this Mac,
  llama.cpp, Ollama, LM Studio): there the list is most of what the model
  reads, and a small model copies from it instead of looking at the photo — in
  one test, Gemma 4 E4B asked for the start numbers on motocross photos
  returned tulips, meadows and plant families instead. *Always* and *Never*
  override that. The line under the menu says what *Automatic* does with the
  model you picked. Two kinds of keyword are never sent: the *Species* branch
  the species model writes, and the top-level keywords LrGeniusAI files its
  keywords under.

---

## Advanced options: AI & Prompt

### AI model settings

**Temperature**, **Analysis depth** and **Max Tokens**, and **Replace ß with ss**
for German output.

Which of the two generation settings applies depends on the model; one that
does not is greyed out, and a line under them says why:

- **Analysis depth** (*Fast* / *Balanced* / *Thorough*) applies to the cloud
  models that think before they answer — GPT-5 and later, the o-series,
  Gemini 2.5 and later, and Claude — and sets how long they think. *Fast* is the default and
  is enough for most photos; *Thorough* can help with hard cases (naming a bird
  or a plant, reading a sign, a busy scene) but is slower and uses more tokens,
  which the cloud providers bill. The plug-in raises the token limit for
  thinking on its own, so a higher depth usually does not need a higher **Max
  Tokens**.
- **Temperature** applies to the local models — the built-in llama.cpp engine,
  Ollama, LM Studio and an Other AI server — and to the cloud models that do
  not reason (`gpt-4.1`, Gemini 2.x). Lower values give more consistent
  wording. Models that reason set their own temperature (several refuse any
  other value); Gemini 2.5 takes both settings. The models *On this Mac* (MLX)
  use their own sampling settings, so neither setting applies to those.

### Instructions / Prompt

Prompt templates. The text box holds the selected template's instructions, and
what is in it *replaces* the backend's built-in persona for that run rather
than being appended to it.

A template is a *system* prompt: it decides which expert is looking at the
photo, which vocabulary they reach for, how specific they are allowed to be,
and what they must never invent. It does not decide the output fields, the
language or the keyword structure — those come from the request itself, from
the switches on this dialog. So picking a template changes the voice and the
precision of what you get, not its shape.

**Default** is the analytical voice: species, landmarks, vehicle makes,
described precisely. Unchanged, and still what every catalog uses unless you
pick otherwise.

**Family & Everyday Photos** is the album voice: who is in the picture, what
they are doing, where, and what the occasion appears to be. It asks for the
people by the names your catalog already has on them and for the place in the
title, and it is explicitly forbidden to invent what it was not given — no
relationships, no birthdays or weddings, no landmark the photo's own data does
not support.

The genre templates each bring a working vocabulary and a specific line they
will not cross:

- **Wildlife & Nature** — field-biologist naming: common name plus the
  scientific name where it is certain, genus or family where it is not, with
  behaviour, life stage, habitat and season. It will not anthropomorphise or
  guess a species.
- **Landscape & Travel** — landform and terrain in the words a map would use,
  plus light, weather and season. It will not invent a named peak, lake, trail
  or landmark.
- **Architecture & Urban** — building type, period and style, materials and the
  elements carrying the composition. It names a specific building or architect
  only when it is certain.
- **Events & Weddings** — the part of the day a frame belongs to, people by
  name or by role, and the details that make a frame findable months later. It
  will not guess relationships, traditions or the meaning of a ritual.
- **Sports & Action** — the sport, the discipline and the phase of play, filed
  the way a wire caption is. It will not invent a team, a competition or a
  score.
- **Street & Documentary** — observational restraint: the gesture, the light,
  the geometry, the setting, with dignity toward everyone in the frame and no
  inferred story.
- **Portrait & Studio** — the kind of portrait and the craft behind it,
  lighting pattern included. It will not speculate about the person.
- **Product & Stock** — commercial keywording a buyer would actually type: shot
  type, material, finish, negative space, concept. Brands only when legibly
  visible.
- **Food & Drink** — the dish, its components, the preparation and the styling,
  without inventing an ingredient or a dietary claim.
- **Night & Astro** — what is actually in the sky and how the frame was made,
  without inventing a catalogue designation or an event.

The people-facing templates pair with **People's names from face recognition**
and **Location** below; without those switches they have nothing to name.

Both are ordinary templates once they appear: edit them, add your own, delete
what you do not want. A template you delete stays deleted, and one you rewrite
stays rewritten — the plug-in only ever offers each built-in once. "Reset to
defaults" in the prompt dialog brings both back.

Template changes made in this dialog — edits, new templates, deletions — are
kept when you start the run and dropped when you press **Cancel**, the same as
every other setting here.

**Clearing a template's text** is allowed and is saved: an empty template means
"no persona of my own", and the run uses the backend's built-in one instead of
being sent an empty instruction. The template itself stays in the menu — it is
empty, not deleted.

**Default** is the one template the Delete button refuses, because it is the
fallback every other selection resolves to. If it is missing from an older
install it is put back the next time the plug-in loads; that is a repair, not a
re-offer, and it leaves the templates you deleted deleted.

---

## Advanced options: Context

Extra information sent alongside the photo to improve accuracy:

- **Existing Keywords** — the photo's keywords go into the prompt.
- **People's names from face recognition** — the names Lightroom put on the
  faces are sent, separately from the keywords and labelled as the people in
  the picture. Two things follow: a person called *Ivo* is no longer read as
  scenery and turned into "Ivo Beach", and the model is asked to *use* the
  names, so a photo of two tagged people gets "Ivo and Myriam on the beach"
  rather than "a man and a woman on a beach". With several people named and no
  way to tell which face is which, it names them together rather than guessing
  who is who.

  Its own switch since it is its own decision: a name identifies a person, and
  a household happy to send "beach, sunset" to a cloud provider may well not
  want to send "Ivo, Myriam" with it. Untick it and no name from your catalog
  leaves the computer — for AI edits either, which never had a checkbox of
  their own and follow this one. On upgrade it inherits whatever **Existing
  Keywords** was set to, so nothing starts being sent that was not being sent
  before.
- **Folder Names**
- **Location** — on by default, and the place reaches the prompt from whichever
  of these knows it:
  1. Lightroom's own location fields (Sublocation, City, State/Province,
     Country) as the catalog holds them, which is also the only version that
     includes a place you corrected after import;
  2. failing that, what the file itself carries — its IPTC/EXIF, and the XMP
     sidecar beside a raw original;
  3. failing that, the photo's GPS coordinates, looked up against an offline
     list of ~145,000 places (GeoNames `cities1000`, bundled — nothing is asked
     of the network). This is what covers the common case where Lightroom's
     address lookup only ever *suggested* a city and you never confirmed it:
     the suggestions are not stored anywhere the plug-in can read, but the
     coordinates are. The prompt marks a looked-up place as looked up, and says
     "near" when the nearest known place is more than 5 km away, so the model
     names the area rather than inventing a landmark.

  Raw coordinates only leave your machine if no place name can be worked out at
  all. Untick the option and nothing about where the photo was taken is sent.

  Two configurations used to lose the location silently, and no longer do:
  **Submit originals instead of exports** (Plug-in Manager) and an **export size
  above 2048 px**. Both make the backend re-encode the image, and the JPEG it
  produces has no metadata left to read.
- **Ask for context before each batch** — opens a dialog where you can type
  context for the upcoming photos by hand

---

## Advanced options: Saving

### Catalog Integration

- **Write generated data to Lightroom catalog** — off means results are stored
  in the backend only, and you apply them later with *Help →
  Plug-in Extras → Restore Saved AI Metadata...*.
- **Let me review each photo before saving** (in the first dialog) — opens a validation dialog per
  photo. A species identification appears there too, read-only (there is
  nothing to reword in a taxonomic name) with its own *Save species* tickbox.
  **Discard** and **Cancel** now drop the species along with everything else —
  before, the species fields, the look-up links and the species keywords were
  written whichever button you pressed. Cancel stops the review there, and the
  completion dialog says how many photos were left untouched. The same dialog
  also names the photos the run's own totals count as done but never wrote:
  those you discarded in the review, and those skipped for having no photo ID.
  A photo whose data cannot be read back from the backend appears under
  **Warnings** rather than disappearing. After a run that keeps existing data,
  only text that would be written can be ticked, a photo with no new text is not
  shown, and **Discard** removes only what the run generated. Warnings are listed however the run
  ends: a run you stop from the progress bar, and one in which every photo
  failed, now show what the run had already found as well.
- **First read titles, captions and keywords from the catalog** — pushes the metadata you
  already have into the backend first, so the AI does not overwrite it blindly.

### Data Handling

- **Mode: Create everything again, replacing existing AI data** vs **Keep existing AI
  data, only add what is missing** (default).
- **Write: Add to existing titles and captions instead of replacing them** — adds the new text
  below what is already in the field rather than overwriting it.

**Photos that have only some of the text.** Suppose your photos have keywords
from an earlier run and you now tick *Title* as well. When you keep existing
data, LrGeniusAI first counts the photos that have some text but lack a field
you ticked, and asks before it sends anything:

- **Fill in empty fields** generates only what is missing. Each of these photos
  is sent to the AI model once, which a cloud provider may charge for.
- **Leave them as they are** runs the rest without them.
- **Cancel** stops the run.

A field counts as missing only when it is empty both in LrGeniusAI's index and
in Lightroom, so a title you typed yourself is never generated over. Generated
keywords are added to the ones a photo has. With *First read titles, captions and
keywords from the catalog* ticked, keywords you already have in Lightroom count as
keywords, and none are generated for that photo.

Keeping existing data also protects your edits in Lightroom: text the run did
not generate is written only into fields that are empty there.

---

## Related tasks

- **Restore Saved AI Metadata** — apply stored results to the catalog
  later, or after a failed write.
- **Import Metadata from Catalog** — one-way sync of your Lightroom metadata
  into the backend database. The top-level keyword is left out of the keywords
  it sends: it only groups the AI keywords, it does not describe the photo.
