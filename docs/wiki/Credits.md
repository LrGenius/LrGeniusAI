# Credits & Dependencies

LrGeniusAI is made possible by these amazing open-source projects and AI frameworks.

## Core Backend Dependencies
- **YuNet**: Fast, lightweight face detector from the OpenCV Model Zoo; provides the face boxes and five landmarks. [GitHub](https://github.com/opencv/opencv_zoo)
- **FaceNet (facenet-pytorch)**: Inception-ResNet-v1 with VGGFace2 weights; produces the face embeddings that group photos by person. [GitHub](https://github.com/timesler/facenet-pytorch)
- **MediaPipe Face Mesh V2 and Blendshape V2** (Apache-2.0): Google's face landmark and facial-expression models from the Face Landmarker; culling reads eye state (open, half closed, closed), smile and gaze per face from them. Converted to ONNX with tf2onnx. [Guide](https://ai.google.dev/edge/mediapipe/solutions/vision/face_landmarker) · [GitHub](https://github.com/google-ai-edge/mediapipe)
- **RF-DETR-Seg Nano** (Apache-2.0): Roboflow's real-time detector with instance masks, trained on COCO, built on a DINOv2 backbone; culling finds the subject of a photo with it to tell focus on the subject from focus on the background. Exported to ONNX with Roboflow's `rfdetr` package. [GitHub](https://github.com/roboflow/rf-detr)
- **AuraFace (fal.ai)**: ArcFace-style ResNet-100 trained on commercially usable data, Apache-2.0; the optional, more accurate face recognizer. [Hugging Face](https://huggingface.co/fal/AuraFace-v1)
- **SigLIP2 (NaFlex)** (Apache-2.0): Google's `siglip2-so400m-patch16-naflex` ([SigLIP 2, Tschannen et al., 2025](https://arxiv.org/abs/2502.14786)), the vision-language model behind semantic search and the photo genre; it keeps each photo's aspect ratio. Exported with Hugging Face Transformers. [Model](https://huggingface.co/google/siglip2-so400m-patch16-naflex)
- **AestheticSigLIP**: Gowthami Somepalli's `AestheticSigLIP`, a SigLIP 2 So400m NaFlex encoder fine-tuned to score photos from 1 to 9, which provides the *Aesthetic score*. Apache-2.0. [Model](https://huggingface.co/somepago/AestheticSigLIP)
- **CLIP-IQA**: The prompt-pair method (Wang, Chan & Loy, *Exploring CLIP for Assessing the Look and Feel of Images*, AAAI 2023) behind the moment, emotion and kiss-gate questions culling asks of a photo. [Paper](https://arxiv.org/abs/2207.12396)
- **OpenCLIP**: The framework BioCLIP 2 is loaded and exported with. [GitHub](https://github.com/mlfoundations/open_clip)
- **ONNX Runtime**: Cross-platform, high performance ML inferencing, used via the `ort` crate for SigLIP2, BioCLIP 2, YuNet and FaceNet. [Website](https://onnxruntime.ai/)
- **LanceDB**: Embedded vector database storing embeddings and metadata. [Website](https://lancedb.com/)
- **axum / tokio**: Async HTTP server and runtime for `geniusai-server`. [GitHub](https://github.com/tokio-rs/axum)
- **Hugging Face Tokenizers**: The reference our tokenizer for the SigLIP2 text tower is tested against. [GitHub](https://github.com/huggingface/tokenizers)
- **rmcp** (Apache-2.0): The official Rust SDK for the Model Context Protocol; serves the `/mcp` endpoint AI agents connect to, and connects the in-app chat to the same tools. [GitHub](https://github.com/modelcontextprotocol/rust-sdk)

## Species Identification

- **BioCLIP 2** (MIT): The vision model behind on-device species identification, trained on the tree of life. [Project](https://imageomics.github.io/bioclip-2/) · [Model](https://huggingface.co/imageomics/bioclip-2) · [Paper](https://arxiv.org/abs/2505.23883)
- **TreeOfLife-200M** (CC0-1.0): The 200-million-image dataset BioCLIP 2 was trained on. Its precomputed text embeddings *are* the taxonomy the plugin classifies against — LrGeniusAI ships a pruned subset of them. [Dataset](https://huggingface.co/datasets/imageomics/TreeOfLife-200M)
- **GBIF Backbone Taxonomy**: The source of the common names shown alongside each scientific name, via TreeOfLife-200M's label files. [DOI 10.15468/39omei](https://doi.org/10.15468/39omei)
- **pybioclip**: The reference implementation whose preprocessing and rank-aggregation semantics `lrg-ml::bioclip` reproduces in Rust. [GitHub](https://github.com/Imageomics/pybioclip)

## Local Inference Engines
- **llama.cpp**: Runs GGUF vision models in-process on Windows (Vulkan) and in the `-vulkan`/`-cuda` Docker images, via the `llama-cpp-2` bindings. [GitHub](https://github.com/ggml-org/llama.cpp)
- **NVIDIA CUDA**: The `-cuda` Docker image is built on NVIDIA's CUDA container images and ships their CUDA runtime and cuBLAS, under NVIDIA's license. [Images](https://hub.docker.com/r/nvidia/cuda)
- **Mesa**: Its Vulkan drivers run the `-vulkan` Docker image on AMD and Intel GPUs. [Website](https://mesa3d.org/)
- **llguidance**: Turns JSON Schemas into decode-time constraints, so local models return valid structured output. [GitHub](https://github.com/guidance-ai/llguidance)
- **MLX & mlx-swift-lm**: Apple's array framework and its language-model package, powering the `lrgenius-mlx` sidecar on Apple silicon. [GitHub](https://github.com/ml-explore/mlx-swift-lm)
- **Gemma, Qwen-VL and SmolVLM**: The open-weights vision models offered in the built-in model catalogs.

## AI Model Providers & Interfaces
- **Google Gemini**: Large language models for multimodal analysis.
- **OpenAI / ChatGPT**: Advanced conversational AI and embeddings.
- **Anthropic Claude**: Vision-capable language models through Anthropic's Messages API. [Website](https://platform.claude.com/)
- **Ollama**: Run open-source large language models locally. [Website](https://ollama.ai/)
- **LM Studio**: Discover, download, and run local LLMs. [Website](https://lmstudio.ai/)

## Utilities & SDKs
- **roxmltree** (MIT OR Apache-2.0): Read-only XML tree the backend parses Lightroom's XMP sidecars, develop presets and profiles with (`lrg-develop::xmp`). [GitHub](https://github.com/RazrFalcon/roxmltree)
- **sha2** (MIT OR Apache-2.0): SHA-256 from the RustCrypto project; the backend verifies self-update downloads with it (`lrg-api`) and derives stable mask and correction ids for generated develop presets (`lrg-develop::build`). [GitHub](https://github.com/RustCrypto/hashes)
- **JSON.lua** (CC-BY 3.0): A complete JSON encoder/decoder in Lua by Jeffrey Friedl, vendored into the plugin. [Upstream](http://regex.info/blog/lua/json)
- **Adobe Lightroom Classic SDK**: The Lua API the plugin frontend is built on.
- **Hugging Face Hub**: Distribution for the downloadable local models.

## Tooling & Project Infrastructure
- **Automaat/lightroom-mcp** (MIT): A second open-source Lightroom Classic plugin, by Marcin Skalski, pairing an `.lrplugin` with an MCP server. Its CI/CD setup is where this project's workflow trigger scoping, per-workflow concurrency groups, commit-SHA pinning of *every* action (not just third-party ones), the pinned `busted` revision, and the "stamp the version, then read the stamp back" rule came from — the last of which turned up a bug that had shipped in every release. Its plugin also documents a couple of Lightroom SDK behaviours worth knowing — among them how LrSocket behaves across plug-in reloads and on Windows (its issues #110, #121, #128, #134, #137), which decided the shape of LrGeniusAI's agent bridge: a receive-only socket as a doorbell, everything else over HTTP. No code was taken from it. [GitHub](https://github.com/Automaat/lightroom-mcp)
- **StyLua, luacheck, busted**: Formatting, linting and headless unit tests for the plugin's Lua.
- **Wikimedia Commons photographers**: The public culling benchmark is made from 120 quality images on Wikimedia Commons, each under the free licence named with it, with its author, in [`testdata/cull_bench/sources.toml`](https://github.com/LrGenius/LrGeniusAI/blob/main/server-rs/testdata/cull_bench/sources.toml). Only measurements made from them are in the repository, not the photographs. See [Dev-Image-Culling-Benchmark.md](Dev-Image-Culling-Benchmark.md).
- **torchvision** (BSD-3-Clause): Its Mask R-CNN and Keypoint R-CNN place the defects of that benchmark — where the subject and the eyes are. A build-time tool in `server-rs/scripts`, never shipped.
- **pre-commit**: Runs the formatters, linters and the docs checker before every commit.

Full licence texts for the third-party source vendored into this repository are in [THIRD-PARTY-NOTICES.md](https://github.com/LrGenius/LrGeniusAI/blob/main/THIRD-PARTY-NOTICES.md).

---
Developed by **Bastian Machek (LrGenius / Fokuspunk)** and **AI agents**.
