# Help: Built-In Local AI Models (llama.cpp & MLX)

The backend can run vision models **itself** — no Ollama, no LM Studio, no
other app to install or keep running. You pick a model in the Plug-in Manager,
click *Download*, and analysis happens entirely on your machine.

**There is nothing to choose.** Each platform ships one built-in engine, and the
Plug-in Manager shows that one:

| Platform | Engine | Provider name | GPU acceleration |
|---|---|---|---|
| macOS (Apple silicon) | MLX (helper process) | `mlx` | Metal |
| Windows | llama.cpp (in-process) | `llamacpp` | Vulkan, CPU fallback |
| Docker image `-vulkan` / `-cuda` (Linux) | llama.cpp (in-process) | `llamacpp` | Vulkan / CUDA, CPU fallback |

macOS ships MLX because it is Apple's native inference stack and the faster of
the two on Apple silicon. The two engines use **different model files**, so a
model downloaded for one is not usable by the other — worth knowing if you move
a catalog between a Mac and a PC, since each machine needs its own download.

LrGeniusAI is released for Apple silicon Macs and 64-bit Windows, and its
backend as Docker images for Linux (amd64 and arm64). The engine follows the
backend, not Lightroom: a Mac whose Backend server URL points at a Docker image
or a PC gets the llama.cpp box, since MLX can only run on a backend on this
Mac. The default Docker image has no local engine; the `-vulkan` and `-cuda` ones
run llama.cpp on the Docker host's GPU — see
[Docker with GPU Access](Help-Docker-GPU).

---

## 1. Download a model

1. Open `File → Plug-in Manager → LrGeniusAI`.
2. Scroll to **AI on this computer** and its **AI writing model** box. It offers
   MLX models on a Mac whose backend runs on that Mac, and llama.cpp models on
   Windows and for a backend elsewhere. (New installation? The Setup Wizard's
   **Download Everything Recommended** does this step for you.)
3. Pick an entry from the dropdown and click **Download**. The list shows the
   approximate download size; the models are several gigabytes, so this takes a
   while on a slow connection.
4. When the download finishes, the **Installed** line lists the model.
5. In *Tag & Describe Photos*, choose the model from the **AI Model**
   dropdown — it appears as `On this Mac · <model>` (MLX) or
   `On this PC · <model>` (llama.cpp). When the download finishes, the
   plug-in also offers to make it the model for AI metadata right away.

The curated lists are short on purpose: every entry is an ungated repository
(no Hugging Face token needed) and a **vision** model, since a text-only model
would look selectable and then fail on the first photo.

### llama.cpp (GGUF)

| Model | Download | Comfortable RAM |
|---|---|---|
| Gemma 4 E4B *(recommended)* | ~6.3 GB | 16 GB |
| Gemma 4 12B (QAT, highest quality) | ~7.2 GB | 24 GB |
| Ministral 3 8B (balanced alternative) | ~6.1 GB | 16 GB |
| Qwen3.5 9B (balanced alternative) | ~6.5 GB | 16 GB |
| Qwen2.5-VL 3B / 7B | ~3.4 / 6.5 GB | 8 / 16 GB |
| SmolVLM 500M (testing only) | ~0.7 GB | 4 GB |

A GGUF model is always a **pair** of files: the weights plus an `mmproj` vision
projector, which is what lets the model see the photo. The download fetches
both.

### MLX (Apple silicon)

| Model | Download | Comfortable RAM |
|---|---|---|
| Gemma 4 E4B *(recommended)* | ~5.2 GB | 16 GB |
| Gemma 4 E2B (faster, lower quality) | ~3.6 GB | 8 GB |
| Gemma 4 12B (QAT, highest quality) | ~11.0 GB | 32 GB |
| Ministral 3 8B (balanced alternative) | ~5.6 GB | 16 GB |
| Qwen3-VL 4B (balanced alternative) | ~3.1 GB | 8 GB |

An MLX model is a **directory** (config, safetensors shards, tokenizer), not a
single file — that difference is only visible if you go looking on disk.

### A model that is not in the list

The last entry of the dropdown, **Other model from Hugging Face…**, downloads
any other model. Pick it, click **Download**, and paste the model's name or the
address of its Hugging Face page:

- **MLX:** an MLX conversion of a vision model, e.g.
  `mlx-community/gemma-3-12b-it-qat-4bit`. The quantization is part of the name
  (`…-4bit`, `…-8bit`).
- **llama.cpp:** a GGUF repo that includes the vision projector, e.g.
  `ggml-org/gemma-3-12b-it-GGUF`. `Q4_K_M` is taken unless you name another
  quantization after a colon: `ggml-org/gemma-3-12b-it-GGUF:Q8_0`.

**Check** looks at the model *before* anything is downloaded, and refuses one
that cannot work, saying why:

| Refused because | What to do |
|---|---|
| It does not exist, or is private | Check the name; paste the page's address instead. |
| It is gated (licence to accept, sign-in needed) | Use an ungated copy — mlx-community, lmstudio-community and ggml-org publish most models without a gate. |
| It is text-only | Pick a vision model: Gemma 3/4, Qwen2.5-VL, Qwen3-VL, Mistral 3, SmolVLM. |
| MLX: not an MLX conversion, or a GGUF | Use the model's MLX version, usually `mlx-community/<name>-4bit`. |
| MLX: an architecture or image processor the built-in engine cannot run | Pick another model; the message lists the supported types. |
| MLX: no chat template or tokenizer | Pick another conversion of the model. |
| GGUF: no vision projector (`mmproj`) | Use a repo that includes one (ggml-org and lmstudio-community usually do). |
| GGUF: the quantization is split into several files | Pick a smaller one, e.g. `:Q4_K_M`. |

A model that passes is shown with its download size and the memory it needs
next to what the computer has — with a warning when that is more than it can
comfortably spare — before you confirm the download. It is not in the tested
list, so try it on a few photos before a big run: how well a model follows the
answer format only shows in use.

The files are pinned to the revision that was checked. An MLX model goes into
a folder named after it in the MLX model directory (`org--name` if a different
model already has that name); a GGUF model into its own folder in the
llama.cpp model directory. It then shows up like any other installed model.

---

## 2. Reusing models you already have

Neither engine forces a second copy of a model you already downloaded
elsewhere:

- **llama.cpp** scans its own model directory plus any GGUFs under
  `~/.lmstudio/models`.
- **MLX** scans its own model directory, `~/.lmstudio/models` (LM Studio ships
  an MLX engine on Apple silicon), and the `huggingface-cli` cache at
  `~/.cache/huggingface/hub`. A model from that cache is listed under its repo
  name (`gemma-3-12b-it-qat-4bit`), not under the snapshot hash the cache
  stores it as; a model you had picked under the old hash name keeps working.
  Only models that come with a chat template are listed, so other models in
  that cache (such as the SigLIP2 search model) are skipped.
- **llama.cpp** pairs a model with the vision projector (`mmproj`) in the
  *same folder* only, so each LM Studio model folder is paired on its own.

Anything found there shows up in the **Installed** list and the model dropdown.
A download that is still in progress is never listed.

---

## 3. Advanced settings (llama.cpp only)

Under the llama.cpp section:

- **Context size (tokens)** — the total window the model holds at once.
- **Photos in parallel** — how many photos are decoded concurrently. Each one
  takes a share of the context size.
- **Layers on the GPU** — `0` runs entirely on the CPU; anything that does not
  fit in VRAM stays on the CPU anyway.

Context size and photos-in-parallel trade against each other, and the trade is a
plain division: llama.cpp splits its cache between the photos it decodes at once,
so **each photo gets context size ÷ photos in parallel**. The prompt — including
the catalog keywords, if **Catalog vocabulary** is set to *Always* — plus **Max Tokens** has to fit inside
that share, not inside the full context. The defaults (8192 and 1) hand the whole
8192 to one photo; setting two photos in parallel halves it to 4096 each without
using any more memory. The plug-in reports the per-photo figure next to the
loaded model. The backend reduces the parallel count with a warning rather than
overrunning it. **Max Tokens** is a ceiling: when it does not fit beside a
photo's prompt, the answer gets the rest of that photo's share instead — an
answer needs a few hundred tokens, so this rarely matters. Only a prompt that
leaves fewer than 256 tokens for the answer is refused, before the model runs.
Leave the fields empty for sensible defaults. Changing any of them reloads the
model on the next request.

**MLX has no equivalent knobs**, and that is a deliberate limitation rather than
an oversight: when indexing, the MLX decoder allocates a fresh cache per photo,
so there is no shared prompt prefix to size a context window around, and it
processes one photo at a time.

---

## 4. Things worth knowing

- **Local is slower than cloud.** Expect seconds to tens of seconds per photo
  depending on model size and hardware. Start with a small batch to get a feel
  for the throughput before queueing thousands of photos.
- **First request loads the model**, which can take a while for a multi-gigabyte
  file. Subsequent photos are much faster.
- **Avoid keyword aliases and bilingual keywords with local models.** Both turn
  every keyword into an object rather than a plain string, and small local
  models handle that structure badly — measured on Gemma 4 E4B, the same photo
  produced 19 keywords with plain strings and *zero* with the object form. The
  Tag & Describe dialog warns when you combine them.
- **Leave Catalog vocabulary on Automatic.** Automatic does not send your
  catalog's keywords to models on this computer. Five hundred of them are most
  of what a photo's request carries, and a small model copies from the list
  instead of looking at the photo: asked for the start numbers on motocross
  photos, Gemma 4 E4B returned tulips, meadows and plant families, and no
  number. *Always* sends them anyway.
- **Quality still trails frontier cloud models** on tricky scenes. If a batch
  comes back weak, compare against `gemini-2.5-flash` on the same 10–20 photos
  before tuning anything else.

---

## 5. Troubleshooting

**"MLX runs only on Apple silicon Macs"**
The released macOS build is Apple silicon only, so seeing this means the backend
is running under Rosetta or was built for the wrong architecture. Reinstall with
the official `.pkg`.

**MLX says the helper is missing**
The MLX engine needs the `lrgenius-mlx` helper next to the server binary. Ship
it by reinstalling the backend with the official macOS `.pkg`; if you build
from source, see [Server README](Dev-Server-README) for the `xcodebuild` step.
Since MLX is the only built-in engine on macOS, this is worth fixing rather
than working around.

**"This backend build has no local-model support"** (Windows)
The backend was compiled without the `llamacpp` feature. Official Windows
release builds have it; a self-built binary needs
`cargo build --release -p lrg-server --features llamacpp`. On macOS this
message means the backend is a Windows-style build — the macOS release ships
MLX instead and never reports llama.cpp support.

**The model dropdown shows no local models**
Nothing is installed yet, or the download did not finish. Check the
**Installed** line in the Plug-in Manager, and re-run the download if needed —
an interrupted download is discarded rather than offered as a broken model.

**Analysis is very slow or the machine swaps**
The model is too large for your RAM. Move down a size (Gemma 4 E2B or
Qwen2.5-VL 3B), or reduce **Photos in parallel** to 1.

**"the local model started repeating itself and was stopped after N tokens"**
The model fell into a loop on this photo, and the backend stopped it early
instead of letting it run to Max Tokens. Raising Max Tokens does not help. Try
another local model for these photos or, with llama.cpp, a slightly higher
**Temperature** in the run dialog (MLX does not use that setting when it
analyzes photos). With Gemma 4 this was frequent before LrGeniusAI rendered its
prompts in Gemma 4's own turn format; if it still happens often, report it with
the backend log (see *Diagnostics* below).

**"the local model's answer was cut off after N tokens"**
The answer genuinely ran out of room. Raise **Max Tokens**, or **Context size**
when the prompt is large (the message names the prompt's size).

**"this photo's prompt is … tokens, which leaves … for the answer"**
The prompt alone fills nearly all of one photo's share, so no answer fits —
lowering **Max Tokens** does not help. Raise **Context size**, or set **Photos in
parallel** to 1 (which hands the whole context to a single photo). The message
says what fills the window: when it is *the photo itself* (Qwen2.5-VL spends
several thousand tokens on a large image, Gemma a few hundred), choose a smaller
export size; when it is *the text*, shrink the keyword taxonomy, or — if
**Catalog vocabulary** is set to *Always* — set it back to *Automatic*.

**Diagnostics**
When the backend runs with `--debug` (start it by hand; the plug-in uses a
backend that already answers), its log shows the start and end of an
answer that could not be used (`local model answer for … is not valid JSON`
or `… stopped while repeating itself`), and every run logs
`LLM tokens over N photo(s), K failed: in=… out=…`. The line
`llama engine ready: … n_ctx=… n_ctx_per_photo=…` shows the context the model
actually runs with; it should match **Context size** ÷ **Photos in parallel**.

---

## See also

- [Help: Choosing AI Model](Help-Choosing-AI-Model) — cloud vs local comparison
- [Help: Ollama Setup](Help-Ollama-Setup) — external local server alternative
- [Help: LM Studio Setup](Help-LM-Studio-Setup) — external local server alternative
- [Troubleshooting](Troubleshooting)
