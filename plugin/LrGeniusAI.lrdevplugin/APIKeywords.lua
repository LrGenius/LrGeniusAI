-- Clustering similar keywords and merging them in the index.
-- Part of SearchIndexAPI; the request code it uses is in APISearchIndex.lua.

-- Polling cadence for the async clustering job. The first polls come quickly so
-- short runs feel responsive; longer runs settle into a slower cadence.
local CLUSTER_POLL_FAST_INTERVAL = 1
local CLUSTER_POLL_FAST_COUNT = 5
local CLUSTER_POLL_INTERVAL = 3

-- How long the backend may go without reporting a new stage before we give up.
-- This is deliberately not a total run limit: LLM validation of a large keyword
-- branch on a local model legitimately runs for many minutes, and the previous
-- flat 120 s cap aborted those runs mid-flight. What is not legitimate is the
-- backend going quiet, so that — not elapsed time — is what times out.
-- Only applied once the backend has reported progress at least once: a backend
-- older than the progress field reports nothing at all, and a run against one
-- of those must not be read as a stall.
local CLUSTER_STALL_TIMEOUT = 600

-- Backstop for a job that keeps reporting progress but never finishes, and the
-- only limit that applies to a backend with no progress reporting.
local CLUSTER_MAX_TOTAL = 3600

---
---
-- Send a list of keyword names to the backend and receive clusters of semantically
-- similar terms. CLIP embeddings find candidates; an optional LLM validates them.
-- Uses an async job so the HTTP request never times out on large keyword sets.
-- @param keywordNames table Flat list of keyword name strings
-- @param threshold number|nil Cosine similarity threshold (backend default: 0.85 with LLM, 0.88 without)
-- @param options table|nil { provider, model, api_key, server_url }
-- @param cancelScope table|nil LrProgressScope; polling stops early when isCanceled() returns true
-- @param onProgress function|nil Called on every poll with
--        { elapsed = seconds, stage = str|nil, done = n|nil, total = n|nil }
--        so callers can keep a progress UI alive while the job runs
-- @return table|nil { results = {{name,...},...}, warning = str|nil } or nil, err
function SearchIndexAPI.clusterKeywords(keywordNames, threshold, options, cancelScope, onProgress)
	if type(keywordNames) ~= "table" or #keywordNames < 2 then
		return { results = {}, warning = nil }
	end
	local body = { keywords = keywordNames }
	if threshold ~= nil then
		body.threshold = threshold
	end
	if type(options) == "table" then
		if options.provider then
			body.provider = options.provider
		end
		if options.model then
			body.model = options.model
		end
		if options.api_key then
			body.api_key = options.api_key
		end
		if options.server_url then
			body.server_url = options.server_url
		end
	end

	-- Start async job
	local startUrl = SearchIndexAPI.url("KEYWORDS_CLUSTER_START")
	local startResp, startErr = SearchIndexAPI._request("POST", startUrl, body, 30)
	if startErr or not startResp or not startResp.job_id then
		log:error("clusterKeywords: failed to start async job: " .. tostring(startErr))
		return nil, startErr or "no job_id returned"
	end

	-- Poll until done. Every poll reports back to the caller so the UI keeps
	-- moving even while a single LLM round-trip runs for minutes.
	local jobId = startResp.job_id
	local statusUrl = SearchIndexAPI.url("JOB_STATUS", jobId)
	local startedAt = LrDate.currentTime()
	local lastStageAt = startedAt
	local lastStageKey = nil
	local sawProgress = false
	local pollCount = 0

	local function notify(stage, done, total)
		if not onProgress then
			return
		end
		local okCb, cbErr = LrTasks.pcall(function()
			onProgress({
				elapsed = LrDate.currentTime() - startedAt,
				stage = stage,
				done = done,
				total = total,
			})
		end)
		if not okCb then
			log:warn("clusterKeywords: progress callback failed: " .. tostring(cbErr))
		end
	end

	notify(nil, nil, nil)

	while true do
		pollCount = pollCount + 1
		local interval = (pollCount <= CLUSTER_POLL_FAST_COUNT) and CLUSTER_POLL_FAST_INTERVAL or CLUSTER_POLL_INTERVAL
		LrTasks.sleep(interval)
		LrTasks.yield()
		if cancelScope and cancelScope:isCanceled() then
			return nil, "canceled"
		end

		local poll, pollErr = SearchIndexAPI._request("GET", statusUrl, nil, 15)
		if pollErr or not poll then
			log:error("clusterKeywords: status poll failed: " .. tostring(pollErr))
			return nil, pollErr or "status poll failed"
		end
		if poll.status == "done" then
			local res = poll.result or {}
			return { results = res.results or {}, warning = res.warning }
		elseif poll.status == "error" then
			log:error("clusterKeywords: job failed: " .. tostring(poll.error))
			return nil, poll.error or "cluster job failed"
		end

		-- "running" → surface the backend's stage and keep polling
		local progress = (type(poll.progress) == "table") and poll.progress or {}
		local stageKey = tostring(progress.stage) .. "/" .. tostring(progress.done) .. "/" .. tostring(progress.total)
		local now = LrDate.currentTime()
		if progress.stage ~= nil then
			sawProgress = true
		end
		if stageKey ~= lastStageKey then
			lastStageKey = stageKey
			lastStageAt = now
		end
		notify(progress.stage, progress.done, progress.total)

		if sawProgress and now - lastStageAt > CLUSTER_STALL_TIMEOUT then
			log:error(
				"clusterKeywords: backend stopped reporting progress after "
					.. string.format("%.0f", now - startedAt)
					.. "s (last stage: "
					.. tostring(lastStageKey)
					.. ")"
			)
			return nil, "clustering stalled"
		end
		if now - startedAt > CLUSTER_MAX_TOTAL then
			log:error("clusterKeywords: job exceeded the maximum run time of " .. CLUSTER_MAX_TOTAL .. "s")
			return nil, "clustering timed out"
		end
	end
end

-- Push successfully merged keyword pairs to the backend so its stored photo
-- metadata reflects the same deduplication that was applied in the catalog.
-- @param pairs table Array of {duplicateName, canonicalName} tables
-- @return table|nil { updated_photos = n } or nil, err
function SearchIndexAPI.applyKeywordMerges(pairs)
	if type(pairs) ~= "table" or #pairs == 0 then
		return { updated_photos = 0 }
	end
	local merges = {}
	for _, pair in ipairs(pairs) do
		table.insert(merges, { duplicate = pair.duplicateName, canonical = pair.canonicalName })
	end
	local url = SearchIndexAPI.url("KEYWORDS_APPLY_MERGES")
	local result, err = SearchIndexAPI._request("POST", url, { merges = merges }, 60)
	if err then
		log:error("applyKeywordMerges failed: " .. tostring(err))
		return nil, err
	end
	return result
end
