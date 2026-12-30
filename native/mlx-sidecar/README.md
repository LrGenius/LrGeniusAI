# lrgenius-mlx — the MLX inference sidecar

A small Swift executable that runs vision-language models on Apple silicon
through [MLX](https://github.com/ml-explore/mlx-swift-lm). The Rust backend
(`server-rs/crates/lrg-mlx`) spawns it and drives it over a JSON-lines protocol
on stdio; it never listens on a socket and never downloads anything.

This is the `mlx` provider. It sits alongside `llamacpp` rather than replacing
it — see [Which backend does what](#which-backend-does-what).

## Building

**`swift build` does not work.** mlx-swift's own README is explicit that SwiftPM
on the command line cannot compile MLX's Metal shaders; a binary built that way
loads fine and then dies on the first inference with:

```
MLX error: Failed to load the default metallib. library not found
```

Use `xcodebuild`, and install the Metal toolchain first — Xcode 26 ships the
Metal compiler as a separate downloadable component:

```bash
xcodebuild -downloadComponent MetalToolchain      # ~690 MB, once per machine

cd native/mlx-sidecar
xcodebuild build \
  -scheme lrgenius-mlx \
  -destination 'platform=macOS,arch=arm64' \
  -configuration Release \
  -derivedDataPath .build/xcode \
  -skipPackagePluginValidation \
  -skipMacroValidation
```

`-skipPackagePluginValidation` is needed because mlx-swift carries a build
plugin (`CudaBuild`) that Xcode otherwise stops to ask about — which a CI runner
can never answer.

**Xcode 27.1: `extraneous argument label 'capabilities:'` in
`MLXFoundationModels`.** That module wraps Apple's FoundationModels and was
written against a beta SDK. Nothing here uses it, and `Package.swift` turns off
the `FoundationModelsIntegration` trait that pulls it in — but Xcode keeps the
package graph it resolved earlier, and deleting only
`.build/xcode/SourcePackages` is not enough. If an existing `.build/xcode`
still fails this way, delete the whole `.build/xcode` (or build into a fresh
`-derivedDataPath`) and build again.

The products land in `.build/xcode/Build/Products/Release/`:

| File | Why it matters |
| --- | --- |
| `lrgenius-mlx` | the executable |
| `mlx-swift_Cmlx.bundle` | MLX's compiled Metal kernels |
| `swift-transformers_Hub.bundle`, `swift-crypto_Crypto.bundle` | tokenizer resources |

**The bundles must ship next to the executable.** They are found through
`Bundle.module`, which resolves relative to the binary; move the binary alone
and you get the metallib error above. `installers/macos/build_pkg.sh` copies all
of them into `/Applications/LrGeniusAI/Server/`.

## Running it by hand

The protocol is one JSON object per line in, one per line out, with `id` echoed
back. Handy for debugging without the Rust server in the way:

```bash
printf '%s\n' \
  '{"id":1,"op":"load","model_dir":"/path/to/gemma-4-e2b-it-4bit"}' \
  '{"id":2,"op":"generate","requests":[{"system_prompt":"","stable_prompt":"Name three primary colours.","per_photo_prompt":"","max_tokens":40,"temperature":0.0}]}' \
  '{"id":3,"op":"shutdown"}' \
  | ./.build/xcode/Build/Products/Release/lrgenius-mlx
```

Operations: `ping`, `load`, `generate`, `chat`, `status`, `unload`,
`shutdown`. The Rust side uses `load`, `generate` and `chat`; the rest exist for
exactly this kind of manual poking.

`chat` answers a conversation with one assistant turn:

```bash
'{"id":2,"op":"chat","chat":{"messages":[{"role":"system","text":"Be brief."},{"role":"user","text":"Name three primary colours."}],"max_tokens":40,"temperature":0.0}}'
```

`role` is `system`, `user` or `assistant`; a turn may carry `images` (a list
of the payloads described below), and `schema` constrains the answer as in
`generate`. While it decodes, the sidecar writes `{"id":2,"delta":"..."}` lines
with the next piece of text, then the usual response with the whole answer as
the one entry in `results`. Unconstrained answers arrive as a single delta at
the end: that decode path hands back token ids, not text.

**A conversation's cache carries over to its next turn.** The sidecar keeps the
KV cache a constrained chat turn leaves, with the tokens it holds, and the next
turn prefills only what follows the part the two share; `prefix_reused` says
when that happened. The cache carries on as it is when the new prompt repeats
all of it (the answer included, token for token), is trimmed back to where they
part when its layers allow it, and otherwise a copy taken right after the last
prompt serves — Gemma's sliding-window layers cannot be trimmed once a prompt
outgrows the window (512 tokens for Gemma 4 E4B), and every chat prompt does.
Nothing is reused when a new photo follows the shared part (its pixels go in
with the whole prompt), when the photos so far differ (in tokens every photo is
the same run of placeholders, so they are compared by content), or for Qwen-VL
and GLM models, which work out positions from the whole prompt. Indexing
clears it, as it does on llama.cpp. Measured with Gemma 4 E4B and the agent
chat's ~4,000-token prompt: the first token after 70–210 ms instead of 3.7 s.

The chat's grammar is kept too: after the turn the matcher is rolled back by
exactly the tokens it accepted and reused while the schema stays the same —
compiling the chat's schema (every tool) took ~2 s.

Both need a decode loop that takes the caller's cache, which the library's
`GuidedGenerationLoop` does not, so the chat runs `ChatDecodeLoop`, an adapted
copy. It also fixes one thing: when the grammar forces tokens after a sampled
one (fast-forward), the library feeds only the forced tokens through the
model, so the model never sees the token it sampled; the copy feeds that token
first. Indexing still uses the library's loop, bug included.

stdout carries protocol lines *only*. Logs go to stderr, which the Rust
supervisor inherits so they land in the server log. Nothing in the target may
`print`.

Photos are not embedded in the JSON: a decoded photo is several megabytes and
base64 would inflate every batch line by a third on top of that. The Rust side
writes raw RGB to a temp file and sends `{path,width,height,channels}`.

A request that cannot be read as JSON is answered with `"ok": false` and `id` 0,
since its own ID is unknown. The backend gives a load 15 minutes, and a
generation 10 minutes per photo, without a sign of life; after that it stops the
sidecar and starts a new one for the next request.

## Where models come from

The sidecar only ever loads a local directory. Everything else — discovery,
the curated catalog, downloading — lives in the Rust backend
(`crates/lrg-api/src/mlx_models.rs`) so that there is one download queue and one
progress bar for every model the app fetches.

An MLX model is a Hugging Face repo snapshot (a directory with `config.json`,
safetensors shards and tokenizer files), not a single file like a GGUF. The
backend scans its own model root, `~/.lmstudio/models`, and the Hugging Face CLI
cache, plus `LRG_MLX_MODEL_DIR` as an explicit override.

| Variable | Meaning |
| --- | --- |
| `LRG_MLX_MODEL_ROOT` | where downloads land and discovery scans |
| `LRG_MLX_MODEL_DIR` | use exactly this model directory |
| `LRG_MLX_SIDECAR` | path to `lrgenius-mlx`, overriding the search |

Without `LRG_MLX_SIDECAR` the Rust side looks next to the running server (the
installed layout), then at `native/mlx-sidecar/.build/release/lrgenius-mlx`
relative to a cargo dev build. Note that path is the **SwiftPM** location — if
you build with `xcodebuild` as instructed above, set `LRG_MLX_SIDECAR`.

## Which backend does what

| | `llamacpp` | `mlx` |
| --- | --- | --- |
| Platforms | macOS, Windows, Linux | Apple silicon only |
| Model format | GGUF file + mmproj | model directory |
| In-process | yes | no, a child process |
| Schema-constrained decoding | llguidance | XGrammar |
| Pinned prompt prefix | **yes** | no — see below |
| Chat cache across turns | yes | yes (not Qwen-VL, GLM) |
| Photos per batch | `n_parallel` | 1 |

The prefix difference is the one to understand. `lrg-llama` evaluates the
run-constant half of the prompt once and keeps it in the KV cache across photos.
MLX cannot: `GuidedGenerationLoop.run` allocates a fresh cache per call
(`model.newCache`) with no seam to hand it a pre-filled one, so the stable half
is re-prefilled for every photo and `prefix_reused` is always reported as
`false`. The prompt is still sent pre-split and still ordered
stable-then-volatile, so the ordering is right if that changes upstream.

Two smaller consequences of the same limitation: batches are evaluated one photo
at a time (there is no shared prefix to amortise and one VLM prefill already
saturates the GPU), and the JSON-Schema grammar is compiled per request rather
than cloned, because `GrammarConstraint.clone()` — xgrammar's
`GrammarMatcher::Fork()` — fails with `forkFailed` in this build. (The chat
gets around both with its own loop; see `chat` above.)

**A looping answer is stopped early.** `RepetitionGuard` watches what the model
samples while indexing, with the limits of llama.cpp's guard
(`lrg-llama/src/repetition.rs`). The result then carries `looped: true` with the
text so far, and the backend fails the photo with the same message as on
llama.cpp, minus the hint about Temperature: `GuidedGenerationLoop` always takes
the likeliest token, so the slider has no effect on a schema-constrained answer.
Without the guard a loop ran to Max Tokens: Qwen3.5 9B spent 50 s on one photo.
Chat turns are not watched.

**Control tokens are kept out of answers.** `TokenizerVocabExtractor` hands
them to XGrammar as plain text (`<|channel>`, `<start_of_turn>`, …), so a
model could write one inside a JSON string — Gemma 4 12B did, mid-answer, in
the agent chat. `Engine.withoutControlTokens` blanks their entries before the
grammar vocabulary is built, because XGrammar never accepts a token whose text
is empty; EOS is kept, since it ends an answer. The load log says how many
(23 for Gemma 4). llama.cpp's llguidance excludes them already.

## Dependency pinning

`Package.swift` pins mlx-swift-lm to an exact commit rather than a tag, because
`MLXGuidedGeneration` — the JSON-Schema-constrained decoder — landed on `main`
in July 2026 and is not in any release yet. Going without it was not an option:
every other provider in `lrg-providers` enforces the response schema
server-side, and a small local model left to free-decode JSON truncates it often
enough that the llama.cpp provider has a dedicated error message for exactly
that. Move back to `.upToNextMinor` once a release contains
`Libraries/MLXGuidedGeneration`.

## Testing

The Rust-side integration tests drive a real sidecar against a real model and
are `#[ignore]`d:

```bash
export LRG_MLX_SIDECAR=$PWD/native/mlx-sidecar/.build/xcode/Build/Products/Release/lrgenius-mlx
export LRG_TEST_MLX_MODEL_DIR=/path/to/gemma-4-e2b-it-4bit
cd server-rs && cargo test -p lrg-mlx --test sidecar_smoke -- --ignored
```

## Loading: vision first, text-only only for an unknown architecture

`Engine.load` tries `VLMModelFactory` first. It falls back to `LLMModelFactory`
(text-only, `supports_vision: false`) **only** when the vision factory reports
`ModelFactoryError.unsupportedModelType` — a genuinely text-only architecture.
Any other vision failure (no `preprocessor_config.json`, an unregistered
`processor_class`, mismatched weights) is reported as the load error: the text
factory would load most of those by dropping the vision tower, and every photo
would then fail with "this model is text-only" instead of the real cause.

The backend refuses, before download, a Hugging Face repo whose `model_type` or
`processor_class` this pin does not register (`hf_repo.rs` in `lrg-api`).
`MLX_VISION_MODEL_TYPES` and `MLX_VISION_PROCESSORS` there are copies of
mlx-swift-lm's `VLMTypeRegistry` and `VLMProcessorTypeRegistry` at the pinned
commit — **update them whenever the pin in `Package.swift` moves**.

## Known model incompatibilities

Not every MLX repo loads. `mlx-community/SmolVLM-256M-Instruct-8bit` fails with
a broadcast error (`Shapes (1,576,768) and (1,1024,768)`) because mlx-swift-lm's
Idefics3 processor assumes a 384px vision tower while that model's config says
512. The failure is in the model/library pairing, not in this sidecar — which is
why the curated catalog in `mlx_models.rs` lists only combinations that have
been run.
