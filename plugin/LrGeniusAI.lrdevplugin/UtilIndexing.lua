-- What an indexing run sends: batch and export sizes, and the fields it stores.
-- Part of Util; what every file needs is in Util.lua.

-- Photos per request when llama.cpp is selected and the user has not said
-- otherwise. Kept modest because the whole group has to fit the context
-- window alongside the pinned prefix; the server clamps it further to the
-- engine's own n_parallel.
local DEFAULT_GROUPED_BATCH_SIZE = 4

-- Photos per request when the run never calls an LLM (embeddings, faces,
-- species, cull). Nothing has to fit a context window here, so the ceiling is
-- memory: the server reads the originals one at a time but keeps every
-- normalised JPEG until the batch finishes, which is a few hundred KB each.
local DEFAULT_NON_LLM_BATCH_SIZE = 16

---
-- An unusable override (absent, unparseable, zero, negative, NaN) means the
-- default, matching how the server treats a bad `llm_batch_size`. Zero in
-- particular must not become a literal batch of no photos.
--
local function clampBatch(configured, default)
	local n = tonumber(configured)
	if n == nil or n ~= n or n < 1 then -- n ~= n catches NaN
		return default
	end
	return math.floor(n)
end

---
-- How many photos to send per indexing request.
--
-- Two different reasons to group, with different limits:
--
-- * A run without the `metadata` task never talks to a model that cares how
--   many photos arrive together, so it groups regardless of provider. The win
--   is one HTTP round trip instead of N, plus the server's parallel passes
--   (file read, decode/resize, culling metrics and pHash) finally having a
--   batch to spread across cores.
-- * A run that does generate metadata only benefits on the in-process
--   llama.cpp backend, which shares one pinned prompt prefix across the group
--   and decodes them in parallel sequences. Every remote provider is billed
--   and rate-limited per request and gains nothing, so they stay at one photo
--   per request. MLX is local but decodes one photo at a time against a fresh
--   KV cache, so grouping there would only delay the first result without
--   producing any of them sooner.
--
-- Either way grouping requires sending originals by reference — the export
-- path hands the server one temp JPEG at a time.
--
-- This is deliberately a pure function so it can be tested without Lightroom.
-- Note it does not touch maxWorkers: batching is server-side, and the plugin
-- keeps a single worker.
--
-- @param provider string|nil Selected provider name.
-- @param useOriginals boolean Whether originals are submitted by reference.
-- @param isLocalBackend boolean Whether the backend can read local files.
-- @param configured number|string|nil Optional user override.
-- @param llmActive boolean|nil False when the run generates no AI metadata.
--   Absent means "assume it does", which is the behaviour every caller had
--   before the non-LLM path existed.
-- @return number Photos per request; always >= 1.
--
function Util.groupedBatchSize(provider, useOriginals, isLocalBackend, configured, llmActive)
	if not useOriginals or not isLocalBackend then
		return 1
	end
	-- No model in the loop, so no provider policy applies.
	if llmActive == false then
		return clampBatch(configured, DEFAULT_NON_LLM_BATCH_SIZE)
	end
	if type(provider) ~= "string" or provider:lower() ~= "llamacpp" then
		return 1
	end
	return clampBatch(configured, DEFAULT_GROUPED_BATCH_SIZE)
end

---
-- Indexes a batch response's `results` array by photo_id.
--
-- A grouped request can partly succeed, and the aggregate counts do not say
-- which photo failed. The caller needs that to retry only the failures and to
-- fire its per-photo callback only for the ones that landed.
--
-- Each entry's own `warnings` are carried through as well. The response also
-- has a request-level `warnings` list, but that one cannot say which photo
-- lost a signal — and a caller that reports "some photo indexed without face
-- detection" for a group of sixteen has not reported anything actionable.
--
-- @param results table|nil Array of { photo_id, success, error, warnings }.
-- @return table Map of photo_id ->
--   { success = boolean, error = string|nil, warnings = table|nil }.
--
function Util.resultsByPhotoId(results)
	local byId = {}
	if type(results) ~= "table" then
		return byId
	end
	for _, entry in ipairs(results) do
		if type(entry) == "table" and type(entry.photo_id) == "string" then
			byId[entry.photo_id] = {
				success = entry.success == true,
				error = entry.error,
				warnings = type(entry.warnings) == "table" and entry.warnings or nil,
			}
		end
	end
	return byId
end

---
-- True when a run's task list reaches an LLM.
--
-- `metadata` is the only task that does — embeddings, faces, species and cull
-- all run against local ONNX models. Callers use this to decide whether the
-- LLM's batching rules apply or whether the run is free to group as large as
-- memory allows.
--
-- An absent or malformed list means "assume it does": guessing wrong in that
-- direction only costs a smaller batch, while the opposite would send a cloud
-- provider sixteen photos in one request.
--
-- @param tasks table|nil Array of task names.
-- @return boolean
--
function Util.tasksCallLlm(tasks)
	if type(tasks) ~= "table" then
		return true
	end
	for _, task in ipairs(tasks) do
		if task == "metadata" then
			return true
		end
	end
	return false
end

---
-- The Metadata panel values for a photo's aesthetic score and genre.
--
-- Pure so the formatting is tested headless. The score is one decimal, as a
-- string, like every other numeric AI field (the metadata schema declares them
-- all as strings). A score from another export of the model is not written: it
-- is the model's honest answer for that export but not comparable with the
-- scores of this one, and showing it beside current ones would mislead.
--
-- @param aesthetic table|nil The backend's `aesthetic` block from /v1/photos/lookup.
-- @return string|nil The score text ("7.4"), nil when there is no current score.
-- @return string The genre's label, "" when there is none.
--
function Util.aestheticFieldValues(aesthetic)
	if type(aesthetic) ~= "table" then
		return nil, ""
	end
	local score = tonumber(aesthetic.score)
	local scoreText = nil
	if score and aesthetic.outdated ~= true then
		scoreText = string.format("%.1f", score)
	end
	local genre = aesthetic.genre_label
	if type(genre) ~= "string" then
		genre = ""
	end
	return scoreText, genre
end

---
-- Lightroom's `LR_jpeg_quality` for a quality in percent (the Plug-in
-- Manager's "Export JPEG quality in percent").
--
-- The export setting runs from 0 to 1. Lightroom takes anything above 1 as
-- full quality, so passing the percent straight through exported every photo
-- at 100%: about nine times the bytes of 50%, for nothing the models can see.
-- @param percent any The saved preference (prefs.exportQuality), if any.
-- @param default number|nil Percent to use when `percent` is not a number
--   (60 when left out).
-- @return number Between 0.01 and 1.
--
function Util.jpegQualityFromPercent(percent, default)
	local n = tonumber(percent)
	if n == nil or n ~= n then
		n = tonumber(default) or 60
	end
	return math.max(1, math.min(100, n)) / 100
end

--- Photos per export session when indexing exports JPEGs.
Util.DEFAULT_EXPORT_CHUNK_SIZE = 25

---
-- How many photos go into one export session.
--
-- Lightroom renders the photos of one session in parallel, so a session per
-- photo leaves most of the computer idle. One session over the whole
-- selection is the other extreme: Lightroom keeps what a session rendered
-- until the session ends, and on a run of thousands of photos its memory
-- climbs until the computer swaps. A few dozen photos per session keeps the
-- parallel rendering and gives the memory back between sessions.
-- @param configured any The saved preference (prefs.exportChunkSize), if any.
-- @return number Between 1 and 200.
--
function Util.exportChunkSize(configured)
	local n = tonumber(configured)
	if n == nil or n ~= n then
		return Util.DEFAULT_EXPORT_CHUNK_SIZE
	end
	n = math.floor(n)
	if n < 1 then
		return 1
	end
	if n > 200 then
		return 200
	end
	return n
end
