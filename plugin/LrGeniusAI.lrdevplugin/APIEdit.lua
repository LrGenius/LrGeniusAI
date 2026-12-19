-- AI Edit: recipes, edits in the style learned from training examples, the
-- retoucher's edit sessions, and the training examples themselves.
-- Part of SearchIndexAPI; the request code it uses is in APISearchIndex.lua.

---
-- Interprets an /v1/edit/recipe response into the (ok, valueOrError) pair the callers use.
--
-- Extracted from generateEditRecipePhoto so it can be unit tested: the
-- surrounding function builds a multipart body and does HTTP, but every bug
-- this file has had on the edit path was in *reading the reply* — a status
-- spelled differently, a non-table body, an error field nobody forwarded.
--
-- @param response table|nil Decoded response body, or nil on transport failure.
-- @param err string|nil Transport error, when response is nil.
-- @return boolean ok
-- @return table|string responseOrError
function SearchIndexAPI.interpretEditResponse(response, err)
	if not response then
		log:error("Failed to generate AI edit recipe: " .. tostring(err))
		return false, err or "Unknown error"
	end
	if type(response) ~= "table" then
		log:error(
			"AI edit recipe response has unexpected type: "
				.. tostring(type(response))
				.. " value="
				.. tostring(response)
		)
		return false, "Invalid response type from /v1/edit/recipe endpoint: " .. tostring(type(response))
	end
	if response.status == "success" then
		return true, response
	end
	log:error("Unexpected response status for AI edit recipe: " .. tostring(response.status))
	return false, response.error or "Unexpected response status"
end

---

function SearchIndexAPI.generateEditRecipePhoto(photoId, filepath, options)
	if filepath == nil then
		log:error("generateEditRecipePhoto: JPEG is nil")
		return false, "No image data provided"
	end
	if not photoId or photoId == "" then
		log:error("generateEditRecipePhoto: Photo ID is missing")
		return false, "No photo ID provided"
	end

	local filename = LrPathUtils.leafName(filepath)
	options = options or {}
	local url = SearchIndexAPI.url("EDIT")
	local mimeChunks = {}

	table.insert(mimeChunks, { name = "photo_id", value = photoId })
	local cid = SearchIndexAPI.catalogIdForRequests()
	if cid then
		table.insert(mimeChunks, { name = "catalog_id", value = cid })
	end
	if options.provider then
		table.insert(mimeChunks, { name = "provider", value = options.provider })
	end
	if options.model then
		table.insert(mimeChunks, { name = "model", value = options.model })
	end
	if options.api_key then
		table.insert(mimeChunks, { name = "api_key", value = options.api_key })
	end

	table.insert(mimeChunks, { name = "language", value = options.language or prefs.generateLanguage or "English" })
	table.insert(mimeChunks, { name = "temperature", value = SearchIndexAPI._temperatureFor(options) })
	table.insert(mimeChunks, { name = "reasoning_effort", value = SearchIndexAPI._reasoningEffortFor(options) })
	table.insert(mimeChunks, { name = "max_tokens", value = tostring(options.max_tokens or prefs.maxTokens or 2048) })
	-- Unlike the indexing path, the edit endpoint never builds location context
	-- at all (see the module comment in `routes/edit.rs`), so this stays off.
	table.insert(mimeChunks, { name = "submit_gps", value = tostring(options.submit_gps or false) })
	table.insert(mimeChunks, { name = "submit_keywords", value = tostring(options.submit_keywords or false) })
	table.insert(mimeChunks, { name = "submit_face_tags", value = tostring(SearchIndexAPI.wantsFaceNames(options)) })
	table.insert(mimeChunks, { name = "submit_folder_names", value = tostring(options.submit_folder_names or false) })
	table.insert(mimeChunks, { name = "include_masks", value = tostring(options.include_masks ~= false) })

	-- The Creative Controls group and the style-strength slider. These were
	-- assembled by the dialog and then never sent, so the backend applied its own
	-- defaults (every control on, style strength 0.5) and the whole group box was a
	-- no-op. The backend reads absent booleans as `true`, so an unchecked box has to
	-- travel as an explicit "false" rather than simply being omitted.
	local function addBoolOpt(name, value)
		table.insert(mimeChunks, { name = name, value = tostring(value ~= false) })
	end
	addBoolOpt("adjust_white_balance", options.adjust_white_balance)
	addBoolOpt("adjust_basic_tone", options.adjust_basic_tone)
	addBoolOpt("adjust_presence", options.adjust_presence)
	addBoolOpt("adjust_color_mix", options.adjust_color_mix)
	addBoolOpt("do_color_grading", options.do_color_grading)
	addBoolOpt("use_tone_curve", options.use_tone_curve)
	addBoolOpt("use_point_curve", options.use_point_curve)
	addBoolOpt("adjust_detail", options.adjust_detail)
	addBoolOpt("adjust_effects", options.adjust_effects)
	addBoolOpt("adjust_lens_corrections", options.adjust_lens_corrections)
	addBoolOpt("allow_auto_crop", options.allow_auto_crop)
	-- Not a creative control: the backend cannot see the original encoding once
	-- the photo has been exported to JPEG, and the edit guardrails need it to
	-- know whether blown highlights still have anything behind them. Sent
	-- explicitly rather than via addBoolOpt, whose absent-means-true default is
	-- wrong here.
	if options.is_raw ~= nil then
		table.insert(mimeChunks, { name = "is_raw", value = tostring(options.is_raw) })
	end
	if options.style_strength ~= nil then
		table.insert(mimeChunks, { name = "style_strength", value = tostring(options.style_strength) })
	end
	if options.composition_mode then
		table.insert(mimeChunks, { name = "composition_mode", value = tostring(options.composition_mode) })
	end

	if options.user_context then
		table.insert(mimeChunks, { name = "user_context", value = options.user_context })
	end
	if options.edit_intent then
		table.insert(mimeChunks, { name = "edit_intent", value = options.edit_intent })
	end
	if options.existing_keywords then
		table.insert(mimeChunks, { name = "existing_keywords", value = JSON:encode(options.existing_keywords) })
	end
	if options.existing_face_tags then
		table.insert(mimeChunks, { name = "existing_face_tags", value = JSON:encode(options.existing_face_tags) })
	end
	if options.folder_names then
		table.insert(mimeChunks, { name = "folder_names", value = options.folder_names })
	end
	-- Normalized rather than passed through: a prompt field the user emptied
	-- must arrive absent, not as an empty system prompt. See
	-- Util.promptForRequest.
	local promptText = Util.promptForRequest(options.prompt)
	if promptText then
		table.insert(mimeChunks, { name = "prompt", value = promptText })
	end
	if options.date_time then
		table.insert(mimeChunks, { name = "date_time", value = options.date_time })
	end
	SearchIndexAPI._appendLocationChunks(mimeChunks, options)
	if options.server_url then
		table.insert(mimeChunks, { name = "server_url", value = options.server_url })
	end
	SearchIndexAPI._appendLocalEngineChunks(mimeChunks)

	table.insert(mimeChunks, {
		name = "image",
		fileName = filename,
		filePath = filepath,
		contentType = "image/jpeg",
	})

	log:trace("Generating AI edit recipe for photo: " .. filename .. " with id " .. photoId)
	local response, err = SearchIndexAPI._requestMultipart(url, mimeChunks, 720)
	return SearchIndexAPI.interpretEditResponse(response, err)
end

function SearchIndexAPI.styleEdit(photoId, filepath, options)
	if not photoId or photoId == "" then
		log:error("styleEdit: photo_id missing")
		return false, "No photo ID provided"
	end
	options = options or {}
	local url = SearchIndexAPI.url("STYLE_EDIT")
	local mimeChunks = {}

	table.insert(mimeChunks, { name = "photo_id", value = photoId })

	-- Optional extra EXIF context for the style engine
	local function addStr(key)
		if options[key] and tostring(options[key]) ~= "" then
			table.insert(mimeChunks, { name = key, value = tostring(options[key]) })
		end
	end
	addStr("use_llm_fallback")
	addStr("focal_length")
	addStr("capture_time")
	addStr("camera_make")
	addStr("camera_model")
	addStr("iso")
	addStr("aperture")
	addStr("shutter_speed")

	-- Standard edit options, kept for the backend's LLM-fallback contract.
	--
	-- `TaskAiEditPhotos` no longer asks for that fallback — it never sends
	-- `use_llm_fallback`, so the backend's default (off) applies and a photo the
	-- style engine cannot answer for comes back as an error rather than as an
	-- LLM edit. The fields stay because `/v1/edit/style` still accepts them and a
	-- caller that does want the fallback has to be able to send everything
	-- `generateEditRecipePhoto` sends; `addEditOpt` skips whatever is absent,
	-- so the style-engine-only path pays nothing for them.
	local function addEditOpt(key, value)
		if value ~= nil then
			table.insert(mimeChunks, { name = key, value = tostring(value) })
		end
	end
	addEditOpt("provider", options.provider)
	addEditOpt("model", options.model)
	addEditOpt("api_key", options.api_key)
	addEditOpt("language", options.language)
	addEditOpt("temperature", options.temperature)
	addEditOpt("reasoning_effort", options.reasoning_effort)
	addEditOpt("max_tokens", options.max_tokens)
	addEditOpt("prompt", Util.promptForRequest(options.prompt))
	addEditOpt("edit_intent", options.edit_intent)
	addEditOpt("user_context", options.user_context)
	addEditOpt("style_strength", options.style_strength)
	addEditOpt("composition_mode", options.composition_mode)
	addEditOpt("date_time", options.date_time)
	addEditOpt("folder_names", options.folder_names)
	addEditOpt("submit_keywords", options.submit_keywords)
	addEditOpt("submit_face_tags", SearchIndexAPI.wantsFaceNames(options))
	addEditOpt("submit_folder_names", options.submit_folder_names)
	addEditOpt("include_masks", options.include_masks)
	addEditOpt("adjust_white_balance", options.adjust_white_balance)
	addEditOpt("adjust_basic_tone", options.adjust_basic_tone)
	addEditOpt("adjust_presence", options.adjust_presence)
	addEditOpt("adjust_color_mix", options.adjust_color_mix)
	addEditOpt("do_color_grading", options.do_color_grading)
	addEditOpt("use_tone_curve", options.use_tone_curve)
	addEditOpt("use_point_curve", options.use_point_curve)
	addEditOpt("adjust_detail", options.adjust_detail)
	addEditOpt("adjust_effects", options.adjust_effects)
	addEditOpt("adjust_lens_corrections", options.adjust_lens_corrections)
	addEditOpt("allow_auto_crop", options.allow_auto_crop)
	-- Not a creative control: the backend cannot see the original encoding once
	-- the photo has been exported to JPEG, and the edit guardrails need it to
	-- know whether blown highlights still have anything behind them.
	addEditOpt("is_raw", options.is_raw)
	addEditOpt("server_url", options.server_url)

	local styleCatalogId = SearchIndexAPI.catalogIdForRequests()
	if styleCatalogId then
		table.insert(mimeChunks, { name = "catalog_id", value = styleCatalogId })
	end
	if options.existing_keywords then
		table.insert(mimeChunks, { name = "existing_keywords", value = JSON:encode(options.existing_keywords) })
	end
	if options.existing_face_tags then
		table.insert(mimeChunks, { name = "existing_face_tags", value = JSON:encode(options.existing_face_tags) })
	end

	if filepath and LrFileUtils.exists(filepath) then
		local filename = LrPathUtils.leafName(filepath)
		table.insert(mimeChunks, {
			name = "image",
			fileName = filename,
			filePath = filepath,
			contentType = "image/jpeg",
		})
	end

	log:trace("styleEdit: uploading photo_id=" .. tostring(photoId))
	local response, err = SearchIndexAPI._requestMultipart(url, mimeChunks, 180)
	if not response then
		log:error("styleEdit failed: " .. tostring(err))
		return false, err or "Unknown error"
	end
	if response.status == "success" then
		return true, response
	end
	if response.status == "error" then
		return false, response.error or "Style engine error"
	end
	log:error("styleEdit unexpected status: " .. tostring(response.status))
	return false, response.error or "Unexpected response"
end

---
-- The aesthetic score (1..9, higher is better) of one rendered image.
--
-- Stores nothing on the backend: the caller is trying candidate edits, and the
-- score of an intermediate render belongs to no photo record. AI Edit's
-- aesthetic refinement (AestheticRefine.lua) is the caller.
-- @param filepath string A rendered JPEG, as exportPhotoForIndexing produces.
-- @return number|nil score, string|nil error The error is the backend's own
--   words, which for a missing model already say what to do.
---
function SearchIndexAPI.scoreEditedPhoto(filepath)
	if not filepath or not LrFileUtils.exists(filepath) then
		return nil, "No rendered image to score"
	end
	local url = SearchIndexAPI.url("EDIT_SCORE")
	local mimeChunks = {
		{
			name = "image",
			fileName = LrPathUtils.leafName(filepath),
			filePath = filepath,
			contentType = "image/jpeg",
		},
	}
	local response, err = SearchIndexAPI._requestMultipart(url, mimeChunks, 60)
	if not response then
		return nil, err or "Unknown error"
	end
	local score = tonumber(response.score)
	if response.status == "success" and score then
		return score, nil
	end
	return nil, response.error or "Unexpected response"
end

---
-- Opens an AI Edit retoucher session for one photo (`POST /v1/edit/sessions`).
--
-- The backend holds the conversation with the AI model; the answer is the
-- first step: a develop table to apply, or the photographer's style as round
-- 0 when `fields.style_recipe` is set. See EditLoop.lua.
-- @param photoId string
-- @param filepath string The photo rendered as it is now.
-- @param fields table Text fields: provider, model, api_key, server_url,
--   look, instructions, language, max_edits, masks, is_raw, develop_settings
--   (JSON), style_recipe (JSON), the llm_* engine settings.
-- @return boolean ok, table|string the step, or what went wrong.
---
function SearchIndexAPI.startEditSession(photoId, filepath, fields)
	if not photoId or photoId == "" then
		return false, "No photo ID provided"
	end
	if not filepath or not LrFileUtils.exists(filepath) then
		return false, "No rendered image to start from"
	end
	local mimeChunks = { { name = "photo_id", value = photoId } }
	local catalogId = SearchIndexAPI.catalogIdForRequests()
	if catalogId then
		table.insert(mimeChunks, { name = "catalog_id", value = catalogId })
	end
	for key, value in pairs(fields or {}) do
		if value ~= nil and tostring(value) ~= "" then
			table.insert(mimeChunks, { name = key, value = tostring(value) })
		end
	end
	table.insert(mimeChunks, {
		name = "image",
		fileName = LrPathUtils.leafName(filepath),
		filePath = filepath,
		contentType = "image/jpeg",
	})
	-- A local model can take minutes for one answer.
	local response, err = SearchIndexAPI._requestMultipart(SearchIndexAPI.url("EDIT_SESSIONS"), mimeChunks, 900)
	if not response then
		return false, err or "Unknown error"
	end
	if response.status == "success" then
		return true, response
	end
	return false, response.error or "Unexpected response"
end

---
-- Hands the render of the last step back to the session and gets the next
-- step (`POST /v1/edit/sessions/{id}/render`).
-- @param sessionId string
-- @param filepath string The photo rendered with the step applied.
-- @param notes table|nil What Lightroom saw while applying it (an AI mask that
--   found nothing), told to the model.
-- @return boolean ok, table|string the next step, or what went wrong.
---
function SearchIndexAPI.sendEditRender(sessionId, filepath, notes)
	if not filepath or not LrFileUtils.exists(filepath) then
		return false, "No rendered image to send"
	end
	local mimeChunks = {}
	if type(notes) == "table" and #notes > 0 then
		table.insert(mimeChunks, { name = "lightroom_notes", value = JSON:encode(notes) })
	end
	table.insert(mimeChunks, {
		name = "image",
		fileName = LrPathUtils.leafName(filepath),
		filePath = filepath,
		contentType = "image/jpeg",
	})
	local url = SearchIndexAPI.url("EDIT_SESSIONS", sessionId, "render")
	local response, err = SearchIndexAPI._requestMultipart(url, mimeChunks, 900)
	if not response then
		return false, err or "Unknown error"
	end
	if response.status == "success" then
		return true, response
	end
	return false, response.error or "Unexpected response"
end

---
-- Ends an AI Edit session early (`DELETE /v1/edit/sessions/{id}`). Ending one
-- that has already ended is not an error.
-- @param sessionId string
-- @return boolean ok, string|nil error
---
function SearchIndexAPI.endEditSession(sessionId)
	if not sessionId then
		return true, nil
	end
	local response, err = SearchIndexAPI._request("DELETE", SearchIndexAPI.url("EDIT_SESSIONS", sessionId), nil, 30)
	if not response then
		return false, err or "Unknown error"
	end
	return response.status == "success", response.error
end

-- ---------------------------------------------------------------------------
-- Training API functions
-- ---------------------------------------------------------------------------

---
-- Add or update a training example on the backend.
-- @param photoId string        Stable photo identifier.
-- @param filepath string       Path to an exported JPEG for this photo.
-- @param developSettings table Lightroom develop settings (from photo:getDevelopSettings()).
-- @param options table         Optional: label, summary.
-- @return boolean success, table|string response or error message
---
function SearchIndexAPI.addTrainingExample(photoId, filepath, developSettings, options)
	if not photoId or photoId == "" then
		log:error("addTrainingExample: photo_id is missing")
		return false, "No photo ID provided"
	end
	options = options or {}
	local url = SearchIndexAPI.url("TRAINING_ADD")
	local mimeChunks = {}

	table.insert(mimeChunks, { name = "photo_id", value = photoId })
	table.insert(mimeChunks, { name = "develop_settings", value = JSON:encode(developSettings or {}) })

	if options.label and options.label ~= "" then
		table.insert(mimeChunks, { name = "label", value = options.label })
	end
	if options.summary and options.summary ~= "" then
		table.insert(mimeChunks, { name = "summary", value = options.summary })
	end

	-- Send EXIF fields for richer multi-criteria matching.
	if options.focal_length and type(options.focal_length) == "number" then
		table.insert(mimeChunks, { name = "focal_length", value = tostring(options.focal_length) })
	end
	if options.capture_time and type(options.capture_time) == "number" then
		table.insert(mimeChunks, { name = "capture_time", value = tostring(options.capture_time) })
	end
	if options.camera_make and options.camera_make ~= "" then
		table.insert(mimeChunks, { name = "camera_make", value = tostring(options.camera_make) })
	end
	if options.camera_model and options.camera_model ~= "" then
		table.insert(mimeChunks, { name = "camera_model", value = tostring(options.camera_model) })
	end
	if options.iso and type(options.iso) == "number" then
		table.insert(mimeChunks, { name = "iso", value = tostring(options.iso) })
	end
	if options.aperture and type(options.aperture) == "number" then
		table.insert(mimeChunks, { name = "aperture", value = tostring(options.aperture) })
	end
	if options.shutter_speed and options.shutter_speed ~= "" then
		table.insert(mimeChunks, { name = "shutter_speed", value = tostring(options.shutter_speed) })
	end
	-- Recorded with the example so the style engine can keep raw and rendered
	-- sources apart when it blends a white balance: a raw file stores Kelvin in
	-- `Temperature`, a rendered one a -100..100 offset in
	-- `IncrementalTemperature`, and averaging the two produces a number that
	-- means nothing on either scale. The backend reads the family from those
	-- keys in the develop settings first; this is the fallback when neither
	-- is present.
	if type(options.is_raw) == "boolean" then
		table.insert(mimeChunks, { name = "is_raw", value = tostring(options.is_raw) })
	end

	if filepath and LrFileUtils.exists(filepath) then
		local filename = LrPathUtils.leafName(filepath)
		table.insert(mimeChunks, {
			name = "image",
			fileName = filename,
			filePath = filepath,
			contentType = "image/jpeg",
		})
	end

	log:trace("addTrainingExample: uploading photo_id=" .. tostring(photoId))
	local response, err = SearchIndexAPI._requestMultipart(url, mimeChunks, 120)
	if not response then
		log:error("addTrainingExample failed: " .. tostring(err))
		return false, err or "Unknown error"
	end
	if response.status == "ok" then
		return true, response
	end
	log:error("addTrainingExample unexpected status: " .. tostring(response.status))
	return false, response.error or "Unexpected response"
end

---
-- Fetch the list of all training examples from the backend.
-- @return boolean success, table|string examples list or error message
---
function SearchIndexAPI.listTrainingExamples()
	local url = SearchIndexAPI.url("TRAINING_LIST")
	local response, err = SearchIndexAPI._request("GET", url)
	if not response then
		log:error("listTrainingExamples failed: " .. tostring(err))
		return false, err or "Unknown error"
	end
	return true, response.examples or {}
end

---
-- Get the count of stored training examples.
-- @return number|nil count, string|nil error
---
function SearchIndexAPI.getTrainingCount()
	local url = SearchIndexAPI.url("TRAINING_COUNT")
	local response, err = SearchIndexAPI._request("GET", url)
	if not response then
		log:error("getTrainingCount failed: " .. tostring(err))
		return nil, err or "Unknown error"
	end
	return tonumber(response.count) or 0, nil
end

---
-- Delete one training example by photo_id.
-- @param photoId string
-- @return boolean success, string|nil error
---
function SearchIndexAPI.deleteTrainingExample(photoId)
	if not photoId or photoId == "" then
		return false, "No photo ID provided"
	end
	local url = SearchIndexAPI.url("TRAINING_DELETE", photoId)
	local response, err = SearchIndexAPI._request("DELETE", url)
	if not response then
		log:error("deleteTrainingExample failed: " .. tostring(err))
		return false, err or "Unknown error"
	end
	if response.status == "ok" then
		return true, nil
	end
	return false, response.error or "Not found"
end

---
-- Clear ALL training examples from the backend.
-- @return boolean success, string|nil error
---
function SearchIndexAPI.clearAllTrainingExamples()
	local url = SearchIndexAPI.url("TRAINING_CLEAR")
	local response, err = SearchIndexAPI._request("DELETE", url)
	if not response then
		log:error("clearAllTrainingExamples failed: " .. tostring(err))
		return false, err or "Unknown error"
	end
	if response.status == "ok" then
		return true, nil
	end
	return false, response.error or "Unexpected response"
end

---
-- Get aggregate style-profile statistics from the backend.
-- @return table|nil { count, readiness, scene_distribution, exposure, focal_buckets, time_of_day, ... }
-- @return string|nil error message
---
function SearchIndexAPI.getTrainingStats()
	local url = SearchIndexAPI.url("TRAINING_STATS")
	local response, err = SearchIndexAPI._request("GET", url)
	if not response then
		log:error("getTrainingStats failed: " .. tostring(err))
		return nil, err or "Unknown error"
	end
	return response, nil
end
