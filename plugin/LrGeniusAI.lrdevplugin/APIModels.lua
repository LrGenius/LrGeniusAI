-- AI models: what is installed, what providers offer, and the downloads.
-- Part of SearchIndexAPI; the request code it uses is in APISearchIndex.lua.

---
-- Lists the models every provider offers (POST /v1/llm/providers/models).
--
-- Ollama and LM Studio are probed at their default address on this computer.
-- The cloud keys are only sent when asked for, so a health check never costs a
-- cloud round-trip, and the Other AI server is only asked when one is set.
--
-- @param opts table|nil
--        includeCloud: boolean — also list OpenAI, Gemini and Anthropic (sends
--          the keys).
--        serverUrl, serverApiKey: string|nil — check this address instead of the
--          saved one (the settings dialog, before it is saved). "" means none.
--        skipServer: boolean — do not ask the Other AI server at all.
-- @return table|nil { models = { provider = { model, ... } }, servers, warnings }
-- @return string|nil error
--
function SearchIndexAPI.getModels(opts)
	opts = opts or {}
	local function nonEmpty(value)
		if type(value) ~= "string" then
			return nil
		end
		local trimmed = value:gsub("^%s+", ""):gsub("%s+$", "")
		return trimmed ~= "" and trimmed or nil
	end
	local body = {}
	if opts.includeCloud then
		body.openai_apikey = nonEmpty(Secrets.get("chatgptApiKey"))
		body.gemini_apikey = nonEmpty(Secrets.get("geminiApiKey"))
		body.anthropic_apikey = nonEmpty(Secrets.get("anthropicApiKey"))
	end
	if not opts.skipServer then
		local serverUrl = opts.serverUrl
		local serverApiKey = opts.serverApiKey
		if serverUrl == nil then
			serverUrl = prefs and prefs.aiServerUrl
			serverApiKey = Secrets.get("aiServerApiKey")
		end
		body.server_url = nonEmpty(serverUrl)
		if body.server_url then
			body.server_apikey = nonEmpty(serverApiKey)
		end
	end
	local result, err = SearchIndexAPI._request("POST", SearchIndexAPI.url("MODELS"), body, 30)
	if err then
		log:error("getModels failed: " .. tostring(err))
	end
	return result, err
end

function SearchIndexAPI.startClipDownload()
	if not (prefs and prefs.useClip) then
		return
	end

	if SearchIndexAPI.isClipReady() then
		log:trace("CLIP model is already cached")
		return
	end

	local status, err = SearchIndexAPI._request("GET", SearchIndexAPI.url("STATUS_CLIP_DOWNLOAD"))
	if not err and status ~= nil and status.status == "downloading" then
		log:trace("CLIP model download is already in progress")
		return
	end

	local progressScope = LrProgressScope({
		title = LOC("$$$/LrGeniusAI/ClipDownload/ProgressTitle=Downloading AI model for smart photo search"),
		functionContext = nil,
	})

	local url = SearchIndexAPI.url("START_CLIP_DOWNLOAD")
	local body = {}

	local _, postErr = SearchIndexAPI._request("POST", url, body)

	if postErr then
		log:error("startClipDownload failed: " .. postErr)
		return nil, postErr
	end

	LrTasks.startAsyncTask(function()
		while true do
			local loopStatus, loopErr = SearchIndexAPI._request("GET", SearchIndexAPI.url("STATUS_CLIP_DOWNLOAD"))
			if loopErr then
				ErrorHandler.handleError("Error downloading CLIP model", loopErr)
				if progressScope ~= nil then
					progressScope:setCaption(
						LOC("$$$/LrGeniusAI/ClipDownload/Error=Error downloading AI search model: ^1"),
						loopErr
					)
					progressScope:done()
				end
				break
			end

			if loopStatus ~= nil then
				if progressScope ~= nil then
					progressScope:setCaption(
						LOC("$$$/LrGeniusAI/ClipDownload/Downloading=Downloading AI search model...")
					)
				end
				if loopStatus.status == "downloading" then
					progressScope:setPortionComplete(loopStatus.progress, loopStatus.total)
				elseif loopStatus.status == "completed" then
					log:trace("CLIP model download completed")
					progressScope:done()
					LrDialogs.message(
						LOC("$$$/LrGeniusAI/ClipDownload/SuccessTitle=AI Model Download"),
						LOC("$$$/LrGeniusAI/ClipDownload/SuccessMessage=AI search model downloaded successfully."),
						"info"
					)
					break
				elseif
					loopStatus.status == "error"
					or (loopStatus.error and loopStatus.error ~= "null" and loopStatus.error ~= "")
				then
					local error_msg = loopStatus.error or "Unknown download error"
					ErrorHandler.handleError(
						LOC("$$$/LrGeniusAI/ClipDownload/ErrorTitle=Error downloading AI search model"),
						error_msg
					)
					progressScope:done()
					break
				else
					log:warn(
						"startClipDownload: unexpected status '" .. tostring(loopStatus.status) .. "', stopping poll"
					)
					progressScope:done()
					break
				end
			end

			LrTasks.sleep(2)
		end
	end)
end

---
-- Readiness of every local AI model in one call.
--
-- Exists so the setup UI can say "the AI models are ready" instead of making a
-- photographer track which of three neural networks does which job. The
-- per-model calls are still there for the detail view.
--
-- @return table|nil { ready, missing_approx_bytes, families = { {id, name, ready, downloadable, approx_bytes} } }
-- @return string|nil error
--
function SearchIndexAPI.getAssetStatus()
	local res, err = SearchIndexAPI._request("GET", SearchIndexAPI.url("ASSETS_STATUS"))
	if err then
		log:error("getAssetStatus failed: " .. tostring(err))
		return nil, err
	end
	return res
end

---
-- Downloads every model that is missing, under one progress bar.
--
-- Families already on disk are skipped by the backend, so this doubles as
-- "finish setting up" for someone upgrading from a version that only had the
-- search model.
--
---
-- The face recognizer in use and the ones on offer.
-- @return table|nil { active, saved, recognizers = { {id, name, description,
--   ready, active, approx_bytes, downloadable}, ... }, warnings }, string|nil error
---
function SearchIndexAPI.getFaceRecognizer()
	local response, err = SearchIndexAPI._request("GET", SearchIndexAPI.url("FACE_RECOGNIZER"))
	if not response then
		return nil, err or "Unknown error"
	end
	if type(response.recognizers) ~= "table" then
		return nil, response.error or "Unexpected response"
	end
	return response, nil
end

---
-- Switches the face recognizer ("facenet" or "auraface"); the backend saves
-- the choice. Refused while the chosen model is not downloaded.
-- @return table|nil The new state, with `warnings` to show the user;
--   string|nil error
---
function SearchIndexAPI.setFaceRecognizer(recognizer)
	local response, err =
		SearchIndexAPI._request("POST", SearchIndexAPI.url("FACE_RECOGNIZER"), { recognizer = recognizer })
	if not response then
		return nil, err or "Unknown error"
	end
	if response.error then
		return nil, response.error
	end
	return response, nil
end

---
-- Downloads AuraFace with a progress bar and waits for it. Must run in an
-- async task.
-- @return boolean success, string|nil error
---
function SearchIndexAPI.downloadAuraFace()
	local _, postErr = SearchIndexAPI._request("POST", SearchIndexAPI.url("FACE_RECOGNIZER_DOWNLOADS"), {})
	if postErr then
		return false, postErr
	end
	local progressScope = LrProgressScope({ title = "Downloading AuraFace" })
	while true do
		local status, err = SearchIndexAPI._request("GET", SearchIndexAPI.url("FACE_RECOGNIZER_DOWNLOADS"))
		if err then
			progressScope:done()
			return false, err
		end
		if status ~= nil then
			if status.status == "downloading" then
				progressScope:setCaption("Downloading the AuraFace face model...")
				progressScope:setPortionComplete(tonumber(status.progress) or 0, tonumber(status.total) or 0)
			elseif status.status == "completed" then
				progressScope:done()
				return true, nil
			else
				progressScope:done()
				return false, Util.errorText(status.error, "The download stopped without saying why.")
			end
		end
		-- The download goes on in the backend; this only stops watching it.
		if progressScope:isCanceled() then
			progressScope:done()
			return false, "Stopped watching the download. It continues in the backend; try again in a minute."
		end
		LrTasks.sleep(1)
	end
end

function SearchIndexAPI.startAssetDownload()
	local status = SearchIndexAPI.getAssetStatus()
	if status and status.ready then
		log:trace("All AI models are already downloaded")
		return
	end

	local running, runErr = SearchIndexAPI._request("GET", SearchIndexAPI.url("STATUS_ASSETS_DOWNLOAD"))
	if not runErr and running ~= nil and running.status == "downloading" then
		log:trace("Combined model download is already in progress")
		return
	end

	local progressScope = LrProgressScope({
		title = LOC("$$$/LrGeniusAI/AssetDownload/ProgressTitle=Downloading AI models"),
		functionContext = nil,
	})

	local _, postErr = SearchIndexAPI._request("POST", SearchIndexAPI.url("START_ASSETS_DOWNLOAD"), {})
	if postErr then
		log:error("startAssetDownload failed: " .. postErr)
		progressScope:done()
		-- Every caller ignored the returned error, so the POST failure was
		-- invisible; report it here where the request was made. The download
		-- loop reports its own errors the same way.
		ErrorHandler.handleError("Could not start the AI model download", postErr)
		return nil, postErr
	end

	LrTasks.startAsyncTask(function()
		while true do
			local loopStatus, loopErr = SearchIndexAPI._request("GET", SearchIndexAPI.url("STATUS_ASSETS_DOWNLOAD"))
			if loopErr then
				ErrorHandler.handleError("Error downloading AI models", loopErr)
				progressScope:done()
				break
			end

			if loopStatus ~= nil then
				if loopStatus.status == "downloading" then
					-- The current file is the only cue that this is several
					-- models rather than one stalled one, so surface it.
					if loopStatus.current_file and loopStatus.current_file ~= "" then
						progressScope:setCaption(
							LOC("$$$/LrGeniusAI/AssetDownload/File=Downloading ^1...", loopStatus.current_file)
						)
					else
						progressScope:setCaption(
							LOC("$$$/LrGeniusAI/AssetDownload/Downloading=Downloading AI models...")
						)
					end
					progressScope:setPortionComplete(loopStatus.progress, loopStatus.total)
				elseif loopStatus.status == "completed" then
					log:trace("Combined model download completed")
					progressScope:done()
					LrDialogs.message(
						LOC("$$$/LrGeniusAI/AssetDownload/SuccessTitle=AI Model Download"),
						LOC("$$$/LrGeniusAI/AssetDownload/SuccessMessage=The AI models are downloaded and ready."),
						"info"
					)
					break
				elseif
					loopStatus.status == "error"
					or (loopStatus.error and loopStatus.error ~= "null" and loopStatus.error ~= "")
				then
					-- The backend downloads model by model and skips one it cannot
					-- fetch, so by now the others have usually landed. `error` names
					-- each model that is still missing, why, and what to do;
					-- `error_messages` holds one line per such model. The Plug-in
					-- Manager's indicators show which ones are ready.
					local title = LOC("$$$/LrGeniusAI/AssetDownload/ErrorTitle=Error downloading AI models")
					if type(loopStatus.error_messages) == "table" and #loopStatus.error_messages > 0 then
						title = "Not all AI models could be downloaded"
					end
					ErrorHandler.handleError(title, loopStatus.error or "Unknown download error")
					progressScope:done()
					break
				else
					log:warn("startAssetDownload: unexpected status '" .. tostring(loopStatus.status) .. "'")
					progressScope:done()
					break
				end
			end

			LrTasks.sleep(2)
		end
	end)
end

---
-- Preflight gate: stop a run that is about to lose a signal it was asked for.
--
-- /v1/models/assets already knew the models were missing, but nothing consulted
-- it when a run started, so the first sign of trouble was a warning after the
-- indexing time had already been spent. This asks before, while the answer is
-- still cheap.
--
-- Deliberately never blocks on its own failure: if the status call does not
-- answer, the run proceeds and reports whatever actually goes wrong. A gate
-- that turns a flaky health check into "you cannot index" would be worse than
-- the problem it guards.
--
-- @param tasks table The run's `tasks` array (see Util.requiredModelFamilies).
-- @return boolean proceed True to run, false when the user chose to stop.
--
function SearchIndexAPI.confirmModelsReadyForTasks(tasks)
	local required = Util.requiredModelFamilies(tasks)
	if #required == 0 then
		return true
	end

	local status, err = SearchIndexAPI.getAssetStatus()
	if not status or type(status.families) ~= "table" then
		log:warn("Model readiness preflight skipped: " .. tostring(err or "no families in /v1/models/assets"))
		return true
	end

	local missing = Util.missingModelFamilies(status.families, required)
	if #missing == 0 then
		return true
	end

	local names = {}
	local bytes = 0
	for _, family in ipairs(missing) do
		table.insert(names, family.name)
		bytes = bytes + (family.approx_bytes or 0)
	end
	log:warn("Model readiness preflight: missing " .. table.concat(names, ", "))

	local answer = LrDialogs.confirm(
		LOC("$$$/LrGeniusAI/ModelPreflight/Title=Some AI models are not downloaded yet"),
		LOC(
			"$$$/LrGeniusAI/ModelPreflight/Message=This run needs ^1, which is not on disk yet. The photos would be processed without it, and you would have to run this again afterwards to fill in what was skipped.\n\nThe download is about ^2 and only happens once.",
			table.concat(names, ", "),
			Util.formatDownloadSize(bytes)
		),
		LOC("$$$/LrGeniusAI/ModelPreflight/Download=Download now"),
		LOC("$$$/LrGeniusAI/common/Cancel=Cancel"),
		LOC("$$$/LrGeniusAI/ModelPreflight/Continue=Continue without it")
	)

	if answer == "other" then
		log:info("Model readiness preflight: user chose to continue without " .. table.concat(names, ", "))
		return true
	end

	if answer == "ok" then
		-- The download reports through its own progress bar and finishes with
		-- its own dialog, so this run stands down rather than waiting: the
		-- photos are still selected and the same menu item picks up where the
		-- user left off.
		SearchIndexAPI.startAssetDownload()
		LrDialogs.message(
			LOC("$$$/LrGeniusAI/ModelPreflight/StartedTitle=Downloading AI models"),
			LOC(
				"$$$/LrGeniusAI/ModelPreflight/StartedMessage=The download has started. Run this again once it finishes and the photos will be processed with everything you selected."
			),
			"info"
		)
	end

	return false
end

local lastBioclipReadyStatus = nil

---
-- Whether the BioCLIP species model's files are on disk.
--
-- Deliberately the "files present" question, not "loaded in memory" — that one
-- is `/health`'s `species_model`. The Analyze & Index dialog gates its
-- "Identify species" checkbox on this, and a model that has idle-unloaded is
-- still perfectly usable.
--
-- @return boolean ready
-- @return string|nil message
--
function SearchIndexAPI.isBioclipReady()
	local url = SearchIndexAPI.url("BIOCLIP_STATUS")
	local res, err = SearchIndexAPI._request("GET", url)
	if err then
		local errStr = (type(err) == "string") and err or "unknown"
		log:error("isBioclipReady failed: " .. errStr)
		return false, errStr
	end
	if res ~= nil then
		local currentStatus = res.bioclip
		if currentStatus ~= lastBioclipReadyStatus then
			log:trace("BioCLIP species model status: " .. tostring(currentStatus))
			lastBioclipReadyStatus = currentStatus
		end
		return currentStatus == "ready", res.message
	end
	log:error("isBioclipReady: Unknown error")
	return false, "Unknown error"
end

---
-- Resolves a taxon name to species-database links.
--
-- The backend does the resolving (GBIF usage key, iNaturalist taxon id) and
-- caches the result on disk, so this is one localhost round trip per distinct
-- taxon per machine — the network calls behind it happen once, ever.
--
-- Short timeout on purpose: this runs inside the metadata write for every
-- identified photo, and a slow or absent link is never worth stalling an
-- indexing run for. On timeout the caller falls back to search URLs.
--
-- @param name string scientific name
-- @param rank string|nil `species`, `genus`, ... — narrows both lookups
-- @param lang string|nil two-letter language for Wikipedia and common names
-- @return table|nil `{ urls = {...}, gbif_key = n, inat_id = n, resolved = bool }`
-- @return string|nil error
--
function SearchIndexAPI.getSpeciesLinks(name, rank, lang)
	if type(name) ~= "string" or name == "" then
		return nil, "no name"
	end
	local params = { name = SearchIndexAPI._urlEncode(name) }
	if type(rank) == "string" and rank ~= "" and rank ~= "none" then
		params.rank = SearchIndexAPI._urlEncode(rank)
	end
	if type(lang) == "string" and lang ~= "" then
		params.lang = SearchIndexAPI._urlEncode(lang)
	end
	local url = SearchIndexAPI._buildUrlWithParams(SearchIndexAPI.url("SPECIES_LINKS"), params)
	local res, err = SearchIndexAPI._request("GET", url, nil, 20)
	if err then
		local errStr = (type(err) == "string") and err or "unknown"
		log:trace("getSpeciesLinks failed for " .. name .. ": " .. errStr)
		return nil, errStr
	end
	if type(res) == "table" and type(res.links) == "table" then
		return res.links
	end
	return nil, "unexpected response"
end

---
-- Starts the BioCLIP asset download and polls it to completion.
--
-- Mirrors SearchIndexAPI.startClipDownload(). Kept as its own function rather
-- than parameterising that one: the two are triggered from different places at
-- different times, and merging them would mean one shared progress scope for
-- two downloads that can legitimately run at once.
--
function SearchIndexAPI.startBioclipDownload()
	if SearchIndexAPI.isBioclipReady() then
		log:trace("BioCLIP model is already cached")
		return
	end

	local status, err = SearchIndexAPI._request("GET", SearchIndexAPI.url("STATUS_BIOCLIP_DOWNLOAD"))
	if not err and status ~= nil and status.status == "downloading" then
		log:trace("BioCLIP model download is already in progress")
		return
	end

	local progressScope = LrProgressScope({
		title = LOC("$$$/LrGeniusAI/BioclipDownload/ProgressTitle=Downloading AI model for species identification"),
		functionContext = nil,
	})

	local _, postErr = SearchIndexAPI._request("POST", SearchIndexAPI.url("START_BIOCLIP_DOWNLOAD"), {})
	if postErr then
		log:error("startBioclipDownload failed: " .. postErr)
		progressScope:done()
		return nil, postErr
	end

	LrTasks.startAsyncTask(function()
		while true do
			local loopStatus, loopErr = SearchIndexAPI._request("GET", SearchIndexAPI.url("STATUS_BIOCLIP_DOWNLOAD"))
			if loopErr then
				ErrorHandler.handleError("Error downloading BioCLIP model", loopErr)
				progressScope:setCaption(
					LOC("$$$/LrGeniusAI/BioclipDownload/Error=Error downloading species model: ^1"),
					loopErr
				)
				progressScope:done()
				break
			end

			if loopStatus ~= nil then
				progressScope:setCaption(LOC("$$$/LrGeniusAI/BioclipDownload/Downloading=Downloading species model..."))
				if loopStatus.status == "downloading" then
					progressScope:setPortionComplete(loopStatus.progress, loopStatus.total)
				elseif loopStatus.status == "completed" then
					log:trace("BioCLIP model download completed")
					progressScope:done()
					LrDialogs.message(
						LOC("$$$/LrGeniusAI/BioclipDownload/SuccessTitle=Species Model Download"),
						LOC(
							"$$$/LrGeniusAI/BioclipDownload/SuccessMessage=Species identification model downloaded successfully."
						),
						"info"
					)
					break
				elseif
					loopStatus.status == "error"
					or (loopStatus.error and loopStatus.error ~= "null" and loopStatus.error ~= "")
				then
					ErrorHandler.handleError(
						LOC("$$$/LrGeniusAI/BioclipDownload/ErrorTitle=Error downloading species model"),
						loopStatus.error or "Unknown download error"
					)
					progressScope:done()
					break
				else
					log:warn(
						"startBioclipDownload: unexpected status '" .. tostring(loopStatus.status) .. "', stopping poll"
					)
					progressScope:done()
					break
				end
			end

			LrTasks.sleep(2)
		end
	end)
end

---
-- Lists local GGUF models: those already on disk and those offered for download.
--
-- @return table|nil catalog { installed, downloadable, supported, model_dir }
-- @return string|nil error
--
function SearchIndexAPI.getLlmCatalog()
	local res, err = SearchIndexAPI._request("GET", SearchIndexAPI.url("LLM_CATALOG"))
	if err then
		log:error("getLlmCatalog failed: " .. tostring(err))
		return nil, err
	end
	return res
end

---
-- Reports whether a local model is loaded, and with which settings.
--
-- @return table|nil status { status, model_path, supports_vision, n_ctx, n_ctx_seq, n_parallel }
--         n_ctx is the whole KV cache; n_ctx_seq is the share one photo gets.
-- @return string|nil error
--
function SearchIndexAPI.getLlmStatus()
	local res, err = SearchIndexAPI._request("GET", SearchIndexAPI.url("LLM_STATUS"))
	if err then
		log:error("getLlmStatus failed: " .. tostring(err))
		return nil, err
	end
	return res
end

---
-- Checks a Hugging Face model the user typed in, before anything is downloaded.
--
-- @param repo string A model name ("org/name", optionally ":QUANT" for GGUF) or
--        the model page's address.
-- @param engine string "mlx" or "llamacpp".
-- @return table|nil check { repo, revision, installed_name, approx_bytes,
--         est_ram_gb, model_type, quant, files, already_installed, warnings }
-- @return string|nil error Why the model cannot be used, in words for the user.
--
function SearchIndexAPI.checkLlmRepo(repo, engine)
	-- The check makes a few requests to Hugging Face.
	local res, err =
		SearchIndexAPI._request("POST", SearchIndexAPI.url("CHECK_LLM_DOWNLOAD"), { repo = repo, engine = engine }, 60)
	if err then
		-- _request prefixes the backend's message with the HTTP status; the
		-- message itself is what the user needs.
		local message = tostring(err):match("HTTP status: [^%-]+%- (.+)$") or tostring(err)
		return nil, message
	end
	return res
end

---
-- Downloads a local model, showing progress until it finishes.
--
-- Multi-gigabyte download, so it runs in its own async task with a progress
-- scope and polls the server rather than blocking the dialog. Mirrors
-- startClipDownload; the difference is that the model is chosen by the caller.
--
-- @param spec string|table A catalog id from getLlmCatalog(), or
--        { repo = "org/name", engine = "mlx"|"llamacpp", revision = sha } for a
--        model checked with checkLlmRepo().
-- @param onDone function|nil Called with the name the finished model is offered
--        under. Without it, a generic "downloaded" message is shown.
-- @return boolean started
-- @return string|nil error
--
function SearchIndexAPI.startLlmDownload(spec, onDone)
	-- Copied: _request adds db_path to the table it is given.
	local body = {}
	if type(spec) == "table" then
		for k, v in pairs(spec) do
			body[k] = v
		end
	else
		body.id = spec
	end
	if Util.nilOrEmpty(body.id) and Util.nilOrEmpty(body.repo) then
		return false, "No model was chosen to download."
	end

	local status = SearchIndexAPI._request("GET", SearchIndexAPI.url("STATUS_LLM_DOWNLOAD"))
	if status ~= nil and status.status == "downloading" then
		-- Only one model downloads at a time. This used to report success and
		-- drop the request, so the user waited for a model that never came.
		return false, "Another model download is still running. Wait for it to finish, then start this one."
	end

	-- A model from Hugging Face is checked again before the download starts,
	-- which takes a few requests; give it the same time as checkLlmRepo.
	local _, postErr = SearchIndexAPI._request("POST", SearchIndexAPI.url("START_LLM_DOWNLOAD"), body, 60)
	if postErr then
		log:error("startLlmDownload failed: " .. tostring(postErr))
		return false, postErr
	end

	local progressScope = LrProgressScope({
		title = LOC("$$$/LrGeniusAI/LlmDownload/ProgressTitle=Downloading local AI model"),
		functionContext = nil,
	})

	LrTasks.startAsyncTask(function()
		while true do
			local loopStatus, loopErr = SearchIndexAPI._request("GET", SearchIndexAPI.url("STATUS_LLM_DOWNLOAD"))
			if loopErr then
				ErrorHandler.handleError(
					LOC("$$$/LrGeniusAI/LlmDownload/ErrorTitle=Error downloading local AI model"),
					loopErr
				)
				progressScope:done()
				break
			end

			if loopStatus ~= nil then
				if loopStatus.status == "downloading" then
					progressScope:setCaption(
						LOC("$$$/LrGeniusAI/LlmDownload/Downloading=Downloading local AI model...")
					)
					if loopStatus.total and loopStatus.total > 0 then
						progressScope:setPortionComplete(loopStatus.progress, loopStatus.total)
					end
				elseif loopStatus.status == "completed" then
					log:trace("Local model download completed")
					progressScope:done()
					if onDone then
						onDone(loopStatus.installed_name)
					else
						LrDialogs.message(
							LOC("$$$/LrGeniusAI/LlmDownload/SuccessTitle=Local AI Model"),
							LOC(
								"$$$/LrGeniusAI/LlmDownload/SuccessMessage=Local AI model downloaded. Select it as the model for AI metadata."
							),
							"info"
						)
					end
					break
				elseif
					loopStatus.status == "error"
					or (loopStatus.error and loopStatus.error ~= "null" and loopStatus.error ~= "")
				then
					ErrorHandler.handleError(
						LOC("$$$/LrGeniusAI/LlmDownload/ErrorTitle=Error downloading local AI model"),
						loopStatus.error or "Unknown download error"
					)
					progressScope:done()
					break
				else
					log:warn("startLlmDownload: unexpected status '" .. tostring(loopStatus.status) .. "', stopping")
					progressScope:done()
					break
				end
			end

			LrTasks.sleep(2)
		end
	end)

	return true
end

local lastClipReadyStatus = nil
function SearchIndexAPI.isClipReady()
	local url = SearchIndexAPI.url("CLIP_STATUS")
	local res, err = SearchIndexAPI._request("GET", url)
	if err then
		local errStr = (type(err) == "string") and err or "unknown"
		log:error("isClipReady failed: " .. errStr)
		return false, errStr
	end
	if res ~= nil then
		local currentStatus = res.clip
		if currentStatus ~= lastClipReadyStatus then
			if currentStatus == "ready" then
				log:trace("CLIP model is ready")
			else
				log:trace("CLIP model is not ready: " .. tostring(res.message or "no message"))
			end
			lastClipReadyStatus = currentStatus
		end

		if currentStatus == "ready" then
			return true, res.message
		else
			return false, res.message
		end
	end
	log:error("isClipReady: Unknown error")
	return false, "Unknown error"
end
