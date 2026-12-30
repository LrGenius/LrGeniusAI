-- Analyze & Index: exporting photos, sending them to the backend, and the run
-- over a selection that writes the results back.
-- Part of SearchIndexAPI; the request code it uses is in APISearchIndex.lua.

-- Every setting that changes the pixels is stated rather than left to
-- Lightroom's defaults: embeddings, aesthetic scores and faces are compared
-- across runs, so two exports of the same photo have to come out the same.
local EXPORT_SETTINGS = {
	LR_export_destinationType = "specificFolder",
	LR_export_useSubfolder = false,
	LR_format = "JPEG",
	-- The models expect sRGB, and a profile Lightroom picks by default could
	-- change between versions or presets.
	LR_export_colorSpace = "sRGB",
	-- A photo smaller than the export size stays as it is: upscaling adds no
	-- detail, only interpolation the models would read as softness.
	LR_size_doNotEnlarge = true,
	-- LR_jpeg_quality comes from the preference, per session: exportSettingsFor.
	LR_minimizeEmbeddedMetadata = false,
	LR_outputSharpeningOn = false,
	LR_size_doConstrain = true,
	LR_size_maxHeight = tonumber(prefs.exportSize) or 1024,
	LR_size_resizeType = "longEdge",
	LR_size_units = "pixels",
	LR_collisionHandling = "rename",
	LR_includeVideoFiles = false,
	LR_removeLocationMetadata = false,
	LR_embeddedMetadataOption = "all",
}

--- The export settings for one session: the defaults above with the current
--- size and quality preferences (which can change after this file loaded),
--- the temp folder as destination, and `overrides` on top. A fresh table each
--- time, so one caller's override can never leak into the next export.
local function exportSettingsFor(overrides)
	local settings = {}
	for k, v in pairs(EXPORT_SETTINGS) do
		settings[k] = v
	end
	-- 0 to 1, not percent: anything above 1 exports at full quality.
	settings.LR_jpeg_quality = Util.jpegQualityFromPercent(prefs.exportQuality)
	settings.LR_size_maxHeight = tonumber(prefs.exportSize) or 1024
	settings.LR_export_destinationPathPrefix = LrPathUtils.getStandardFilePath("temp")
	for k, v in pairs(overrides or {}) do
		settings[k] = v
	end
	return settings
end

---
-- Exports a photo to a temporary location for processing.
-- @param photo The Lightroom photo object to export.
-- @return string|nil The path to the exported JPEG file, or nil on failure.
-- @return string|nil Why the export failed.
--
function SearchIndexAPI.exportPhotoForIndexing(photo)
	if photo == nil then
		log:error("exportPhotoForIndexing: photo is nil. Probably it got deleted in the meantime.")
		return nil, "the photo is no longer in the catalog"
	end

	local photoName = LrPathUtils.leafName(photo:getFormattedMetadata("fileName"))

	local exportSession = LrExportSession({
		photosToExport = { photo },
		exportSettings = exportSettingsFor(),
	})

	local resultPath = nil
	local failure = "Lightroom did not render it"
	for _, rendition in exportSession:renditions() do
		local success, path = rendition:waitForRender()
		log:trace(
			"Export completed for photo: "
				.. photoName
				.. " Success: "
				.. tostring(success)
				.. " Path: "
				.. tostring(path)
		)
		if success then -- Export successful
			resultPath = path
		else
			-- Error during export
			failure = tostring(path or failure)
			log:error("Failed to export photo for indexing. " .. failure)
			resultPath = nil
		end
	end
	if resultPath == nil then
		return nil, failure
	end
	return resultPath
end

---
-- Exports several photos in one export session. Lightroom renders the photos
-- of one session in parallel, so this is much faster than one session per
-- photo — but keep the batches small (see Util.exportChunkSize): a session
-- holds on to what it rendered until it ends, which is how one session over a
-- whole selection let Lightroom's memory climb through a long run.
-- @param photos table Array of LrPhoto.
-- @param overrides table|nil Export settings to change, e.g. a smaller
--   LR_size_maxHeight for a preview.
-- @param shouldCancel function|nil Returns true to stop: the renditions not
--   yet rendered are cancelled.
-- @return table photo -> path of its JPEG (photos that failed are absent),
--   table photo -> error message for those that failed.
--
function SearchIndexAPI.exportPhotosForIndexing(photos, overrides, shouldCancel)
	if not photos or #photos == 0 then
		return {}, {}
	end

	local exportSession = LrExportSession({
		photosToExport = photos,
		exportSettings = exportSettingsFor(overrides),
	})

	local photoPaths = {}
	local failures = {}
	for _, rendition in exportSession:renditions() do
		local canceled = shouldCancel ~= nil and shouldCancel()
		local success, path
		if canceled then
			LrTasks.pcall(function()
				rendition:skipRender()
			end)
		else
			success, path = rendition:waitForRender()
		end
		-- Same reason as in analyzeAndIndexSelectedPhotos: the rendition knows its
		-- own photo, and a loop counter would mis-key every later path as soon as
		-- Lightroom skips one rendition.
		local photo = rendition.photo
		if canceled then
			log:trace("Export canceled before rendering a photo")
		elseif photo ~= nil then
			local photoName = LrPathUtils.leafName(photo:getFormattedMetadata("fileName"))
			log:trace(
				"Export completed for photo: "
					.. photoName
					.. " Success: "
					.. tostring(success)
					.. " Path: "
					.. tostring(path)
			)
			if success then
				photoPaths[photo] = path
			else
				log:error("Failed to export photo for indexing. " .. (path or "unknown error"))
				failures[photo] = path or "unknown error"
			end
		else
			log:error("Photo is nil in exportPhotosForIndexing, probably it got deleted in the meantime.")
		end
	end
	return photoPaths, failures
end

---
-- Analyzes and indexes a single photo by submitting only its file path; the
-- backend reads and converts the original file (RAW/JPEG/HEIC) itself.
-- Only valid when the backend runs on the same machine (see isLocalBackend).
-- Uses the /v1/index/photos/by-path endpoint; same options as analyzeAndIndexPhoto.
-- @param photoId string
-- @param filePath string Absolute path to the original photo file.
-- @param options table Same as analyzeAndIndexPhoto.
-- @return boolean success, table|string response or error.
--
function SearchIndexAPI.analyzeAndIndexPhotoByReference(photoId, filePath, options)
	if not filePath or filePath == "" then
		log:error("analyzeAndIndexPhotoByReference: no file path")
		return false, "No file path provided"
	end
	if not photoId or photoId == "" then
		log:error("Photo ID is missing")
		return false, "No photo ID provided"
	end

	options = options or {}
	local url = SearchIndexAPI.url("INDEX_BY_REFERENCE")
	local engine = SearchIndexAPI.localEngineFields()

	local body = {
		images = {
			{
				path = filePath,
				photo_id = photoId,
				-- Same per-photo fields the grouped variant forwards; the
				-- capture time is what burst grouping runs on.
				date_time = options.date_time,
				date_time_unix = options.date_time_unix,
				exposure_bias = options.exposure_bias,
				is_raw = options.is_raw,
			},
		},
		catalog_id = SearchIndexAPI.catalogIdForRequests(),
		tasks = options.tasks or {},
		provider = options.provider,
		model = options.model,
		api_key = options.api_key,
		language = options.language or (prefs and prefs.generateLanguage) or "English",
		temperature = SearchIndexAPI._temperatureFor(options),
		reasoning_effort = SearchIndexAPI._reasoningEffortFor(options),
		max_tokens = options.max_tokens or (prefs and prefs.maxTokens) or 2048,
		replace_ss = tostring(options.replace_ss or false),
		generate_keywords = tostring(options.generate_keywords or false),
		generate_caption = tostring(options.generate_caption or false),
		generate_title = tostring(options.generate_title or false),
		generate_alt_text = tostring(options.generate_alt_text or false),
		-- Absent means enabled, matching the backend default: this switch was
		-- inert for a long time and the location context reached the model
		-- regardless, so a caller that does not mention it must not now lose it.
		submit_gps = tostring(options.submit_gps ~= false),
		custom_fields = options.custom_fields and JSON:encode(options.custom_fields) or nil,
		submit_keywords = tostring(options.submit_keywords or false),
		submit_face_tags = tostring(SearchIndexAPI.wantsFaceNames(options)),
		submit_folder_names = tostring(options.submit_folder_names or false),
		user_context = options.user_context,
		existing_keywords = options.existing_keywords and JSON:encode(options.existing_keywords) or nil,
		existing_face_tags = options.existing_face_tags and JSON:encode(options.existing_face_tags) or nil,
		folder_names = options.folder_names,
		prompt = Util.promptForRequest(options.prompt),
		keyword_categories = options.keyword_categories and JSON:encode(options.keyword_categories) or "[]",
		bilingual_keywords = tostring(options.bilingual_keywords or false),
		keyword_secondary_language = options.keyword_secondary_language
			or (prefs and prefs.keywordSecondaryLanguage)
			or "English",
		generate_aliases = tostring(options.generate_aliases or false),
		catalog_keywords = options.catalog_keywords and JSON:encode(options.catalog_keywords) or nil,
		date_time = options.date_time,
		date_time_unix = options.date_time_unix,
		-- Where the catalog says the photo was taken; absent when it does not
		-- know, which is when the backend falls back to the file and then to
		-- the GPS coordinates.
		location_sublocation = options.location_sublocation,
		location_city = options.location_city,
		location_state = options.location_state,
		location_country = options.location_country,
		location_country_code = options.location_country_code,
		gps_latitude = options.gps_latitude and tostring(options.gps_latitude) or nil,
		gps_longitude = options.gps_longitude and tostring(options.gps_longitude) or nil,
		-- The Other AI server, for provider openai_compatible (see AiProviders.connectionOptions).
		-- Ollama and LM Studio are always reached at their default address.
		server_url = options.server_url,
		regenerate_metadata = tostring(options.regenerate_metadata ~= false),
		fill_missing_fields = tostring(options.fill_missing_fields or false),
		filled_fields = options.filled_fields and JSON:encode(options.filled_fields) or nil,
		run_id = options.run_id,
		-- Local-engine tuning. Ignored by every remote provider; changing one
		-- makes the server reload the local model, so these are settings the
		-- user adjusts in Plug-in Manager, not per photo.
		llm_n_ctx = engine.llm_n_ctx,
		llm_n_parallel = engine.llm_n_parallel,
		llm_gpu_layers = engine.llm_gpu_layers,
	}

	log:trace("Analyzing and indexing photo (by reference): " .. tostring(filePath) .. " id " .. photoId)

	local response, err = SearchIndexAPI._request("POST", url, body, 720)

	if not response then
		log:error("Failed to analyze/index photo (by reference): " .. tostring(err))
		return false, Util.errorText(err, "The backend did not respond, and gave no reason.")
	end
	if response.status == "processed" then
		local success_count = response.success_count or 0
		if success_count > 0 then
			log:trace("Successfully processed photo (by reference): " .. tostring(filePath))
			return true, response
		end
		local errMsg = response.error
		if not errMsg and response.error_messages and #response.error_messages > 0 then
			errMsg = table.concat(response.error_messages, " | ")
		end
		log:error("Photo processing failed (by reference): " .. tostring(filePath))
		return false, Util.errorText(errMsg, "Processing failed, and the backend reported no reason.")
	end
	if not Util.nilOrEmpty(response.error) then
		log:error("Backend error (by reference): " .. tostring(response.error))
		return false, response.error
	end
	log:error("Unexpected response status (by reference): " .. tostring(response.status))
	return false, "Unexpected response status"
end

---
-- Analyzes and indexes several photos in one /v1/index/photos/by-path request.
--
-- Worthwhile in two cases, both decided by Util.groupedBatchSize: a run that
-- generates no AI metadata (the server reads, decodes and measures the group
-- in parallel instead of one photo per round trip), and a run on the
-- in-process llama.cpp backend, which evaluates the run-constant prompt prefix
-- once for the whole group and decodes the photos in parallel sequences.
-- Remote providers with metadata on gain nothing and stay at one per request.
--
-- The volatile per-photo context (capture time, existing keywords, folder
-- names) travels inside each `images` entry rather than as a top-level field,
-- because the top-level fields apply to the whole request and would otherwise
-- give every photo in the group the first photo's context.
--
-- @param entries table Array of { photoId, filePath, options } — `options`
--   being that photo's own buildPhotoOptions result.
-- @param options table Run-wide options; supplies everything not per-photo.
-- @return boolean overallSuccess True when at least one photo was indexed.
-- @return table|string response The decoded response, or an error string.
--
function SearchIndexAPI.analyzeAndIndexPhotosByReference(entries, options)
	if type(entries) ~= "table" or #entries == 0 then
		return false, "No photos provided"
	end
	options = options or {}
	local llmRun = Util.tasksCallLlm(options.tasks)

	local images = {}
	for _, entry in ipairs(entries) do
		if not entry.filePath or entry.filePath == "" then
			return false, "No file path provided for " .. tostring(entry.photoId)
		end
		if not entry.photoId or entry.photoId == "" then
			return false, "No photo ID provided"
		end
		local po = entry.options or {}
		table.insert(images, {
			path = entry.filePath,
			photo_id = entry.photoId,
			date_time = po.date_time,
			date_time_unix = po.date_time_unix,
			existing_keywords = po.existing_keywords,
			existing_face_tags = po.existing_face_tags,
			folder_names = po.folder_names,
			exposure_bias = po.exposure_bias,
			is_raw = po.is_raw,
			filled_fields = po.filled_fields,
			user_context = po.user_context,
			location_sublocation = po.location_sublocation,
			location_city = po.location_city,
			location_state = po.location_state,
			location_country = po.location_country,
			location_country_code = po.location_country_code,
			gps_latitude = po.gps_latitude,
			gps_longitude = po.gps_longitude,
		})
	end

	-- Everything below is the same for the whole run, which is exactly why the
	-- server can pin it in its cache.
	local engine = SearchIndexAPI.localEngineFields()
	local body = {
		images = images,
		catalog_id = SearchIndexAPI.catalogIdForRequests(),
		tasks = options.tasks or {},
		provider = options.provider,
		model = options.model,
		api_key = options.api_key,
		language = options.language or (prefs and prefs.generateLanguage) or "English",
		temperature = SearchIndexAPI._temperatureFor(options),
		reasoning_effort = SearchIndexAPI._reasoningEffortFor(options),
		max_tokens = options.max_tokens or (prefs and prefs.maxTokens) or 2048,
		replace_ss = tostring(options.replace_ss or false),
		generate_keywords = tostring(options.generate_keywords or false),
		generate_caption = tostring(options.generate_caption or false),
		generate_title = tostring(options.generate_title or false),
		generate_alt_text = tostring(options.generate_alt_text or false),
		-- Absent means enabled, matching the backend default: this switch was
		-- inert for a long time and the location context reached the model
		-- regardless, so a caller that does not mention it must not now lose it.
		submit_gps = tostring(options.submit_gps ~= false),
		custom_fields = options.custom_fields and JSON:encode(options.custom_fields) or nil,
		submit_keywords = tostring(options.submit_keywords or false),
		submit_face_tags = tostring(SearchIndexAPI.wantsFaceNames(options)),
		submit_folder_names = tostring(options.submit_folder_names or false),
		user_context = options.user_context,
		prompt = Util.promptForRequest(options.prompt),
		keyword_categories = options.keyword_categories and JSON:encode(options.keyword_categories) or "[]",
		bilingual_keywords = tostring(options.bilingual_keywords or false),
		keyword_secondary_language = options.keyword_secondary_language
			or (prefs and prefs.keywordSecondaryLanguage)
			or "English",
		generate_aliases = tostring(options.generate_aliases or false),
		catalog_keywords = options.catalog_keywords and JSON:encode(options.catalog_keywords) or nil,
		-- The Other AI server, for provider openai_compatible (see AiProviders.connectionOptions).
		-- Ollama and LM Studio are always reached at their default address.
		server_url = options.server_url,
		regenerate_metadata = tostring(options.regenerate_metadata ~= false),
		fill_missing_fields = tostring(options.fill_missing_fields or false),
		run_id = options.run_id,
		-- Only meaningful when the LLM runs, and only correct when the group
		-- exists *because* of the LLM. A non-LLM group is sized for decode
		-- throughput, and forcing that number on the provider would override
		-- its own preferred batch size with an unrelated one.
		llm_batch_size = llmRun and tostring(#images) or nil,
		-- Local-engine tuning. Ignored by every remote provider; changing one
		-- makes the server reload the local model, so these are settings the
		-- user adjusts in Plug-in Manager, not per photo.
		llm_n_ctx = engine.llm_n_ctx,
		llm_n_parallel = engine.llm_n_parallel,
		llm_gpu_layers = engine.llm_gpu_layers,
	}

	log:trace("Analyzing and indexing " .. tostring(#images) .. " photos (grouped by reference)")

	-- Scale the timeout with the group: a group of N is roughly N photos' work
	-- in one request. The per-photo budget is the 720s the single-photo call
	-- allows when a model has to generate text, and a far smaller one when the
	-- work is decode plus a local embedding — at 720s a batch of sixteen would
	-- otherwise ask Lightroom to wait three hours before admitting the backend
	-- had died. The floor keeps a small group from timing out on a cold start.
	local perPhoto = llmRun and 720 or 60
	local timeout = math.max(300, perPhoto * #images)
	local response, err = SearchIndexAPI._request("POST", SearchIndexAPI.url("INDEX_BY_REFERENCE"), body, timeout)

	if not response then
		log:error("Failed to analyze/index photo group (by reference): " .. tostring(err))
		return false, err or "Unknown error"
	end
	if response.status == "processed" then
		return (response.success_count or 0) > 0, response
	end
	if response.error then
		log:error("Backend error (grouped by reference): " .. tostring(response.error))
		-- Carry the response through when it names per-photo results, so the
		-- caller can still tell which photos to retry individually.
		if response.results then
			return false, response
		end
		return false, response.error
	end
	log:error("Unexpected response status (grouped by reference): " .. tostring(response.status))
	return false, "Unexpected response status"
end

---
-- Interprets an /v1/index/photos response for a single photo.
--
-- Extracted from analyzeAndIndexPhoto for the same reason as
-- interpretEditResponse. Returns the whole response on success so the caller
-- can read `warnings` off it — a success here can still be degraded.
--
-- @param response table|nil Decoded response body, or nil on transport failure.
-- @param err string|nil Transport error, when response is nil.
-- @param filename string For log lines only.
-- @return boolean ok
-- @return table|string responseOrError
function SearchIndexAPI.interpretIndexResponse(response, err, filename)
	if not response then
		log:error("Failed to analyze/index photo: " .. tostring(err))
		return false, Util.errorText(err, "The backend did not respond, and gave no reason.")
	end
	if type(response) ~= "table" then
		log:error("Index response has unexpected type: " .. tostring(type(response)))
		return false, "Invalid response type from /v1/index/photos endpoint: " .. tostring(type(response))
	end

	if response.status == "processed" then
		local success_count = response.success_count or 0

		if success_count > 0 then
			log:trace("Successfully processed photo: " .. tostring(filename))
			return true, response
		else
			log:error("Photo processing failed: " .. tostring(filename))
			return false, Util.errorText(response.error, "Processing failed, and the backend reported no reason.")
		end
	else
		log:error("Unexpected response status: " .. tostring(response.status))
		return false, "Unexpected response status"
	end
end

function SearchIndexAPI.analyzeAndIndexPhoto(photoId, filepath, options)
	if filepath == nil then
		log:error("JPEG is nil")
		return false, "No image data provided"
	end
	if not photoId or photoId == "" then
		log:error("Photo ID is missing")
		return false, "No photo ID provided"
	end

	local filename = LrPathUtils.leafName(filepath)

	options = options or {}

	local url = SearchIndexAPI.url("INDEX")

	-- Prepare multipart content chunks
	local mimeChunks = {}

	-- Add form fields
	table.insert(mimeChunks, { name = "photo_id", value = photoId })
	local cid = SearchIndexAPI.catalogIdForRequests()
	if cid then
		table.insert(mimeChunks, { name = "catalog_id", value = cid })
	end
	table.insert(mimeChunks, { name = "tasks", value = JSON:encode(options.tasks or {}) })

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
	table.insert(mimeChunks, { name = "replace_ss", value = tostring(options.replace_ss or false) })

	-- Metadata generation options
	table.insert(mimeChunks, { name = "generate_keywords", value = tostring(options.generate_keywords or false) })
	table.insert(mimeChunks, { name = "generate_caption", value = tostring(options.generate_caption or false) })
	table.insert(mimeChunks, { name = "generate_title", value = tostring(options.generate_title or false) })
	table.insert(mimeChunks, { name = "generate_alt_text", value = tostring(options.generate_alt_text or false) })

	-- Context options
	-- Absent means enabled; see the note in indexPhotosByReference.
	table.insert(mimeChunks, { name = "submit_gps", value = tostring(options.submit_gps ~= false) })
	table.insert(mimeChunks, { name = "submit_keywords", value = tostring(options.submit_keywords or false) })
	table.insert(mimeChunks, { name = "submit_face_tags", value = tostring(SearchIndexAPI.wantsFaceNames(options)) })
	table.insert(mimeChunks, { name = "submit_folder_names", value = tostring(options.submit_folder_names or false) })

	if options.user_context then
		table.insert(mimeChunks, { name = "user_context", value = options.user_context })
	end
	if options.existing_keywords then
		table.insert(mimeChunks, { name = "existing_keywords", value = JSON:encode(options.existing_keywords) })
	end
	if options.custom_fields then
		table.insert(mimeChunks, { name = "custom_fields", value = JSON:encode(options.custom_fields) })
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

	table.insert(mimeChunks, { name = "keyword_categories", value = JSON:encode(options.keyword_categories or {}) })
	table.insert(mimeChunks, { name = "bilingual_keywords", value = tostring(options.bilingual_keywords or false) })
	table.insert(mimeChunks, {
		name = "keyword_secondary_language",
		value = options.keyword_secondary_language or (prefs and prefs.keywordSecondaryLanguage) or "English",
	})
	table.insert(mimeChunks, { name = "generate_aliases", value = tostring(options.generate_aliases or false) })

	if options.catalog_keywords then
		table.insert(mimeChunks, { name = "catalog_keywords", value = JSON:encode(options.catalog_keywords) })
	end

	if options.date_time then
		table.insert(mimeChunks, { name = "date_time", value = options.date_time })
	end
	SearchIndexAPI._appendLocationChunks(mimeChunks, options)
	-- Exposure compensation, needed by culling's bracket detection. Only sent
	-- when the camera recorded it; see the note in buildPhotoOptions.
	if type(options.exposure_bias) == "number" then
		table.insert(mimeChunks, { name = "exposure_bias", value = tostring(options.exposure_bias) })
	end
	-- The original's file name, for when `filepath` is a rendition named
	-- differently (a JPEG of a RAW). The backend keeps it as the photo's name.
	if type(options.original_filename) == "string" and options.original_filename ~= "" then
		table.insert(mimeChunks, { name = "original_filename", value = options.original_filename })
	end
	-- Whether the original is raw. Stored with the photo so later work does not
	-- have to re-derive it: the edit guardrails, and the style engine, which
	-- keeps raw (Kelvin `Temperature`) and rendered (`IncrementalTemperature`
	-- offset) white balances apart. Absent when unknown.
	if type(options.is_raw) == "boolean" then
		table.insert(mimeChunks, { name = "is_raw", value = tostring(options.is_raw) })
	end
	if options.server_url then
		table.insert(mimeChunks, { name = "server_url", value = options.server_url })
	end

	-- Regeneration control: if false, the server skips what a photo already
	-- has, and with fill_missing_fields generates the text fields it lacks.
	table.insert(mimeChunks, { name = "regenerate_metadata", value = tostring(options.regenerate_metadata ~= false) })
	table.insert(mimeChunks, { name = "fill_missing_fields", value = tostring(options.fill_missing_fields or false) })
	if options.run_id then
		table.insert(mimeChunks, { name = "run_id", value = options.run_id })
	end
	if options.filled_fields then
		table.insert(mimeChunks, { name = "filled_fields", value = JSON:encode(options.filled_fields) })
	end
	SearchIndexAPI._appendLocalEngineChunks(mimeChunks)

	-- Add file. Originals may be RAW/HEIC/etc. — the backend converts them
	-- based on the file name, so only the content type header varies here.
	local extension = string.lower(LrPathUtils.extension(filename) or "")
	local contentType = "application/octet-stream"
	if extension == "jpg" or extension == "jpeg" then
		contentType = "image/jpeg"
	elseif extension == "png" then
		contentType = "image/png"
	end
	table.insert(mimeChunks, {
		name = "image",
		fileName = filename,
		filePath = filepath,
		contentType = contentType,
	})

	log:trace(
		"Analyzing and indexing photo: "
			.. filename
			.. " with id "
			.. photoId
			.. " and tasks: "
			.. (options.tasks and table.concat(options.tasks, ", ") or "none")
	)

	local response, err = SearchIndexAPI._requestMultipart(url, mimeChunks, 720)

	return SearchIndexAPI.interpretIndexResponse(response, err, filename)
end

---
-- The user's custom fields, in the sets edited on the /v1/ui/custom-fields page.
-- @return table|nil Array of { id, name, fields }, nil when they could not be read
-- @return string|nil error
function SearchIndexAPI.getCustomFieldSets()
	local result, err = SearchIndexAPI._request("GET", SearchIndexAPI.url("CUSTOM_FIELDS"), nil, 30)
	if err or type(result) ~= "table" or type(result.sets) ~= "table" then
		err = err or "the backend gave no answer"
		log:error("getCustomFieldSets failed: " .. tostring(err))
		return nil, tostring(err)
	end
	return result.sets
end

-- Build per-photo analysis options by merging shared options with catalog-derived
-- context (GPS, existing keywords, folder names, capture time, manual user context).
-- Shared by the sequential and parallel pipelines so per-photo payloads stay identical.
local function buildPhotoOptions(photo, photoId, options)
	local photoOptions = {}
	for k, v in pairs(options) do
		photoOptions[k] = v
	end
	-- What the file is called in the catalog. A JPEG rendition is uploaded
	-- under its own name (`018A0344.jpg`), so without this the index would
	-- remember the rendition's name for a photo that is `018A0344.CR3`.
	photoOptions.original_filename = photo:getFormattedMetadata("fileName")
	-- The catalog's own location fields, and only under `submit_gps`: this is
	-- the same context the switch has always governed, just taken from the
	-- source that survives. Reading it out of the image bytes found nothing at
	-- all for a raw original or a full-size JPEG, because normalising those
	-- re-encodes them and the metadata does not survive (issue #321).
	if options.submit_gps ~= false then
		for field, value in pairs(Util.getPhotoLocation(photo)) do
			photoOptions[field] = value
		end
	end
	-- The keyword list is read once and split, but the two halves leave the
	-- machine under their own switches: sending "beach, sunset" and naming the
	-- people in a private photo are different decisions (issue #321).
	local wantsFaceNames = SearchIndexAPI.wantsFaceNames(options)
	if options.submit_keywords or wantsFaceNames then
		local keywords = photo:getFormattedMetadata("keywordTagsForExport")
		if keywords then
			local keywordList
			if type(keywords) == "string" then
				keywordList = Util.string_split(keywords, ",")
			else
				keywordList = keywords
			end
			-- Face tags travel in their own field. Lightroom flattens a named
			-- face into the same comma-separated list as every other keyword,
			-- and a model handed "Ivo" between "beach" and "sunset" reads it as
			-- scenery: "the rocky shore of Ivo Beach" (issue #315). Splitting
			-- them here lets the prompt say which names are people.
			local plainKeywords, faceTags = Util.partitionPersonKeywords(keywordList, Util.getPersonKeywordNames(photo))
			if options.submit_keywords then
				photoOptions.existing_keywords = plainKeywords
			end
			-- Never both: with names off, the split still has to happen, or the
			-- names would ride along inside existing_keywords — which is the
			-- bug #315 fixed, and here it would also defeat the switch.
			if wantsFaceNames and #faceTags > 0 then
				photoOptions.existing_face_tags = faceTags
			end
		end
	end
	if options.submit_folder_names then
		local originalFilePath = photo:getRawMetadata("path")
		if originalFilePath then
			photoOptions.folder_names = Util.getStringsFromRelativePath(originalFilePath)
		end
	end
	local datetime = photo:getRawMetadata("dateTime")
	if datetime ~= nil and type(datetime) == "number" then
		photoOptions.date_time = LrDate.timeToW3CDate(datetime)
		photoOptions.date_time_unix = LrDate.timeToPosixDate(datetime)
	end
	-- Exposure compensation, stored so culling can recognise an exposure
	-- bracket instead of nominating four of its five frames for deletion. Left
	-- absent when the camera did not record it — see Util.getPhotoExif.
	local exposureBias = photo:getRawMetadata("exposureBias")
	if type(exposureBias) == "number" then
		photoOptions.exposure_bias = exposureBias
	end
	-- Stored with the photo so later work does not have to ask the catalog
	-- again: the same file can be edited from a different session, and the
	-- style training in particular keeps raw and rendered originals apart
	-- because their white balances live in different keys on different
	-- scales (Kelvin `Temperature` vs an `IncrementalTemperature` offset).
	-- Absent when the format could not be read; see Util.isRawPhoto.
	local isRaw = Util.isRawPhoto(photo)
	if isRaw ~= nil then
		photoOptions.is_raw = isRaw
	end
	-- Text the index may not know about: a run that fills gaps must not
	-- generate over it.
	if options.fill_missing_fields then
		photoOptions.filled_fields = TextGaps.inLightroom(photo)
	end
	photoOptions.user_context = photo:getPropertyForPlugin(_PLUGIN, "photoContext") or ""
	photoOptions.photo_id = photoId
	return photoOptions
end

-- The warning for a photo whose results were indexed but whose per-photo
-- callback (writing them to the catalog, in Analyze & Index) failed. Before,
-- this went to the log only and the photo counted as a plain success.
local function callbackWarning(filename, err)
	return tostring(filename)
		.. ": indexed, but writing the results to the catalog failed ("
		.. tostring(err)
		.. '). Run "Retrieve Metadata from Backend" on the photo to write them.'
end

---
-- Analyzes and indexes selected photos with LLM processing (metadata, embeddings).
-- Uses JPEG export instead of thumbnails for better reliability.
-- @param selectedPhotos table Array of LrPhoto objects to process.
-- @param progressScope LrProgressScope Progress scope for UI updates.
-- @param options table Processing options (tasks, provider, language, temperature, etc.).
--                Optional options.onPhotoAnalyzed(photo, photoId, progressScope): if provided,
--                invoked inside the worker loop immediately after each photo is successfully
--                analyzed. Lets callers write metadata per-photo as the batch progresses
--                instead of waiting for all photos to finish. Errors in the callback are
--                caught with LrTasks.pcall and logged; the batch continues.
-- @param closeProgressScope boolean|nil When false, does not call :done() on the scope (caller must close).
-- @return string status Status: "success", "canceled", "somefailed", or "allfailed".
-- @return number processed Number of photos processed.
-- @return number failed Number of photos that failed.
-- @return table responses Array of response data from the server for each photo.
-- @return string|nil combinedError Condensed failure messages, nil when nothing failed.
-- @return string|nil warnings Combined warnings from the server.
--
function SearchIndexAPI.analyzeAndIndexSelectedPhotos(selectedPhotos, progressScope, options, closeProgressScope)
	local numPhotos = #selectedPhotos
	if numPhotos == 0 then
		return "success", 0, 0, {}
	end

	if not SearchIndexAPI.pingServer() then
		-- The fifth value is combinedError. Leaving it off is what produced a
		-- "Task Failed" dialog with no cause in it at all: the caller has
		-- nothing else to report from.
		return "allfailed",
			numPhotos,
			numPhotos,
			{},
			"The backend server is not responding. Open Plug-in Manager > LrGeniusAI and use "
				.. "Restart Backend, or check that nothing else is using port 19819."
	end

	options = options or {}
	local shouldCloseScope = (closeProgressScope ~= false)

	-- Only name the LLM when it is actually going to run. A pass that just
	-- computes embeddings or identifies species never talks to it, and
	-- announcing "Processing 400 photos with gemini-2.5-flash" for such a run
	-- is simply wrong — it also sends people looking for an API-key problem
	-- when something unrelated stalls.
	local llmActive = options.enableMetadata and options.model
	if llmActive == nil or not llmActive then
		progressScope:setCaption(
			LOC("$$$/LrGeniusAI/AnalyzeAndIndex/ProcessingPhotosPlain=Processing ^1 photos...", #selectedPhotos)
		)
	else
		progressScope:setCaption(
			LOC(
				"$$$/LrGeniusAI/AnalyzeAndIndex/ProcessingPhotos=Processing ^1 photos with ^2...",
				#selectedPhotos,
				options.model
			)
		)
	end
	progressScope:setPortionComplete(0, numPhotos)

	local photoToProcessStack = {}
	for _, photo in ipairs(selectedPhotos) do
		table.insert(photoToProcessStack, photo)
	end

	local maxWorkers = 1 -- tonumber(prefs.indexingParallelTasks) or 2
	local stats = { processed = 0, success = 0, failed = 0 }
	local processedPhotos = {}
	local activeWorkers = 0
	local keepRunning = true
	-- Opt-in fast path: submit the original file instead of exporting a JPEG.
	-- Local backend gets just the path; remote backends get the raw upload.
	local useOriginals = (prefs and prefs.indexSubmitOriginals == true)
	local chunkSize = Util.exportChunkSize(prefs and prefs.exportChunkSize)

	local errorMessages = {}
	local warningsList = {}
	-- Set when a task of this run threw and stopped it early (see the end of
	-- this function). The task's waiting loop used to wait for a flag the
	-- thrown task never set, so the run hung, through a cancel as well.
	local runError = nil

	if MAC_ENV and numPhotos > 1 and not useOriginals then
		-- Pipelined export/index path (macOS only). A producer drives the export
		-- sessions and pushes rendered JPEG paths into a queue; a consumer POSTs
		-- each photo to the backend as soon as its export completes, so the next
		-- export overlaps with the previous photo's backend round-trip.
		-- Disabled on Windows because earlier multi-worker attempts crashed Lightroom.
		-- Skipped when originals are submitted directly: there is nothing to export.
		--
		-- One session per `chunkSize` photos, not one for the whole selection:
		-- Lightroom keeps what a session rendered until the session ends, and a
		-- single session over thousands of photos is what made its memory climb
		-- through a long run. The producer also waits while a chunk's worth of
		-- rendered files is still queued, so it never runs far ahead of the
		-- backend and temp files cannot pile up.
		local queue = {}
		local producerDone = false
		local consumerDone = false

		local function stopping()
			return progressScope:isCanceled() or not keepRunning
		end

		LrTasks.startAsyncTask(function()
			local idx = 0
			local okProducer, producerErr = LrTasks.pcall(function()
				local chunkStart = 1
				while chunkStart <= numPhotos and not stopping() do
					while #queue >= chunkSize and not stopping() do
						LrTasks.sleep(0.05)
					end
					if stopping() then
						break
					end
					local chunk = {}
					for i = chunkStart, math.min(chunkStart + chunkSize - 1, numPhotos) do
						table.insert(chunk, selectedPhotos[i])
					end
					chunkStart = chunkStart + #chunk
					local exportSession = LrExportSession({
						photosToExport = chunk,
						exportSettings = exportSettingsFor(),
					})
					for _, rendition in exportSession:renditions() do
						idx = idx + 1
						if stopping() then
							LrTasks.pcall(function()
								rendition:skipRender()
							end)
						else
							local success, path = rendition:waitForRender()
							-- The rendition carries its own photo. Pairing by loop counter
							-- instead would silently shift every later photo's analysis onto
							-- the wrong file as soon as Lightroom skips one rendition.
							local photo = rendition.photo
							if photo == nil then
								log:error("Rendition #" .. tostring(idx) .. " carried no photo; skipping it.")
								table.insert(queue, { exportFailed = true, error = "rendition carried no photo" })
							elseif success and path then
								table.insert(queue, { photo = photo, path = path })
							else
								table.insert(queue, { photo = photo, exportFailed = true, error = path })
							end
						end
					end
					log:trace("Indexing export chunk done (" .. tostring(idx) .. " of " .. tostring(numPhotos) .. ")")
				end
			end)
			if not okProducer then
				-- The consumer still indexes what was queued, then stops: the
				-- photos never exported are counted at the end of the run.
				runError = runError or ("Exporting the photos stopped with an error: " .. tostring(producerErr))
				log:error("Indexing export producer failed: " .. tostring(producerErr))
			end
			producerDone = true
			log:trace("Indexing export producer finished (" .. tostring(idx) .. " renditions)")
		end)

		LrTasks.startAsyncTask(function()
			local okConsumer, consumerErr = LrTasks.pcall(function()
				while true do
					if progressScope:isCanceled() or not keepRunning then
						break
					end
					if #queue == 0 then
						if producerDone then
							break
						end
						-- A sleep, not a yield: yielding in a loop keeps this task
						-- spinning on Lightroom's thread while it waits for an export.
						LrTasks.sleep(0.05)
					else
						local item = table.remove(queue, 1)
						local photo = item.photo
						local filename = (photo and photo:getFormattedMetadata("fileName")) or "unknown"

						if item.exportFailed then
							stats.failed = stats.failed + 1
							local msg = "Export failed for " .. filename .. ": " .. tostring(item.error or "unknown")
							table.insert(errorMessages, msg)
							log:error(msg)
						else
							local photoId, photoIdErr = SearchIndexAPI.getPhotoIdForPhoto(photo)
							if photoId then
								local photoOptions = buildPhotoOptions(photo, photoId, options)
								log:trace("Indexing exported JPEG for " .. filename)
								local success, indexResponse =
									SearchIndexAPI.analyzeAndIndexPhoto(photoId, item.path, photoOptions)
								LrTasks.pcall(function()
									LrFileUtils.delete(item.path)
								end)
								if success then
									stats.success = stats.success + 1
									if indexResponse and indexResponse.warnings and #indexResponse.warnings > 0 then
										for _, w in ipairs(indexResponse.warnings) do
											table.insert(warningsList, w)
										end
									end
									if options.onPhotoAnalyzed then
										local okCb, cbErr = LrTasks.pcall(function()
											options.onPhotoAnalyzed(photo, photoId, progressScope)
										end)
										if not okCb then
											log:error(
												"onPhotoAnalyzed callback failed for "
													.. filename
													.. ": "
													.. tostring(cbErr)
											)
											table.insert(warningsList, callbackWarning(filename, cbErr))
										end
									end
								else
									stats.failed = stats.failed + 1
									table.insert(errorMessages, tostring(indexResponse or "Unknown"))
									log:error(
										"Failed to analyze/index photo: "
											.. filename
											.. " Error: "
											.. tostring(indexResponse)
									)
								end
							else
								stats.failed = stats.failed + 1
								table.insert(errorMessages, "Could not compute photo ID: " .. tostring(photoIdErr))
								log:error("Failed to compute photo ID for " .. filename .. ": " .. tostring(photoIdErr))
							end
						end

						stats.processed = stats.processed + 1
						if photo ~= nil then
							table.insert(processedPhotos, photo)
						end
						progressScope:setPortionComplete(stats.processed, numPhotos)
						progressScope:setCaption(
							LOC(
								"$$$/LrGeniusAI/AnalyzeAndIndex/ProcessingPhoto=Processing ^1 successful (^2 total/^3 failed)",
								stats.success,
								numPhotos,
								stats.failed
							)
						)
					end
				end
			end)
			if not okConsumer then
				-- Stops the producer too; the photos not indexed are counted at
				-- the end of the run.
				keepRunning = false
				runError = runError or ("Indexing stopped with an error: " .. tostring(consumerErr))
				log:error("Indexing consumer failed: " .. tostring(consumerErr))
			end
			-- Cancellation/early-stop can leave queued temp files un-indexed; remove them so
			-- we don't leak JPEGs into the OS temp directory.
			for _, item in ipairs(queue) do
				if item.path then
					LrTasks.pcall(function()
						LrFileUtils.delete(item.path)
					end)
				end
			end
			consumerDone = true
			log:trace("Indexing consumer finished")
		end)

		-- Both tasks set their flag however they end (see their pcalls), so this
		-- cannot outlive them.
		while not (producerDone and consumerDone) do
			if progressScope:isCanceled() then
				keepRunning = false
			end
			LrTasks.sleep(0.05)
		end
	else
		-- Grouped indexing. A run that generates no AI metadata groups by
		-- default; one that does only groups on the in-process llama.cpp
		-- backend, so for every other provider groupSize is 1 and the loop
		-- below behaves exactly as it always has. maxWorkers stays 1 either
		-- way: the batching is server-side, not new plugin concurrency.
		--
		-- The two paths read different overrides because they are sized for
		-- different limits — a context window against decode throughput.
		local llmRun = Util.tasksCallLlm(options.tasks)
		local configuredBatch
		if llmRun then
			configuredBatch = options.llm_batch_size or (prefs and prefs.llmBatchSize)
		else
			configuredBatch = prefs and prefs.indexBatchSize
		end
		local groupSize = Util.groupedBatchSize(
			options.provider,
			useOriginals,
			SearchIndexAPI.isLocalBackend(),
			configuredBatch,
			llmRun
		)
		-- photo -> { success, error, response }. Filled a group at a time and
		-- consumed one photo at a time, so the per-photo bookkeeping below
		-- (export fallback, callbacks, progress) is untouched.
		local groupMemo = {}

		---
		-- Sends `photo` plus the next photos still on the stack as one request
		-- and memoises an outcome for each. Photos that cannot go by reference
		-- (videos, offline, no path, no id) are left out and fall through to
		-- the single-photo path on their own turn.
		--
		local function prefillGroup(photo, photoId)
			local entries = {
				{ photoId = photoId, filePath = photo:getRawMetadata("path"), photo = photo },
			}
			for i = 1, math.min(groupSize - 1, #photoToProcessStack) do
				local nextPhoto = photoToProcessStack[i]
				if nextPhoto ~= nil and not nextPhoto:getRawMetadata("isVideo") then
					local nextPath = nextPhoto:getRawMetadata("path")
					if nextPath and nextPhoto:checkPhotoAvailability() then
						local nextId = SearchIndexAPI.getPhotoIdForPhoto(nextPhoto)
						if nextId then
							table.insert(entries, { photoId = nextId, filePath = nextPath, photo = nextPhoto })
						end
					end
				end
			end
			for _, entry in ipairs(entries) do
				entry.options = buildPhotoOptions(entry.photo, entry.photoId, options)
			end

			-- The whole group is one request, so this is the last moment the
			-- user's cancel can be honoured for the next #entries photos.
			if progressScope:isCanceled() then
				return
			end
			-- Name the span before blocking on it: with a group of sixteen the
			-- bar sits still for the length of the request, and a caption that
			-- still reads "Processing 32 successful" looks like a hang.
			if #entries > 1 then
				progressScope:setCaption(
					LOC(
						"$$$/LrGeniusAI/AnalyzeAndIndex/ProcessingGroup=Indexing photos ^1-^2 of ^3...",
						tostring(stats.processed + 1),
						tostring(stats.processed + #entries),
						tostring(numPhotos)
					)
				)
			end

			local ok, response = SearchIndexAPI.analyzeAndIndexPhotosByReference(entries, options)
			-- A transport-level failure has no per-photo detail; leave the
			-- memo empty so every photo retries on its own and can still reach
			-- the export fallback.
			if type(response) ~= "table" then
				log:warn("Grouped indexing failed (" .. tostring(response) .. "); falling back to single photos")
				return
			end

			local byId = Util.resultsByPhotoId(response.results)
			-- Request-level warnings describe the request, not any one photo,
			-- so they are collected once here rather than pinned to whichever
			-- photo happened to come back first. The per-photo lists below say
			-- which photo actually lost a signal.
			if type(response.warnings) == "table" then
				for _, w in ipairs(response.warnings) do
					table.insert(warningsList, w)
				end
			end
			for _, entry in ipairs(entries) do
				local outcome = byId[entry.photoId]
				if outcome ~= nil then
					groupMemo[entry.photo] = {
						success = outcome.success,
						error = outcome.error,
						warnings = outcome.warnings,
					}
				end
			end
			if not ok then
				log:warn("Grouped indexing reported failures; affected photos fall back to single sends")
			end
		end

		-- photo -> path of its already exported JPEG. Filled a chunk at a time
		-- by prefillExports, consumed one photo at a time below.
		local exportMemo = {}

		---
		-- Exports `photo` together with the next photos on the stack in one
		-- export session (Lightroom renders a session's photos in parallel).
		-- Bounded by `chunkSize`, so the session's memory is given back long
		-- before a large run ends. A photo whose export failed has no memo and
		-- gets one more try on its own.
		--
		local function prefillExports(photo)
			local chunk = { photo }
			for i = 1, math.min(chunkSize - 1, #photoToProcessStack) do
				local nextPhoto = photoToProcessStack[i]
				if nextPhoto ~= nil and exportMemo[nextPhoto] == nil then
					table.insert(chunk, nextPhoto)
				end
			end
			if #chunk > 1 then
				progressScope:setCaption(
					"Exporting photos "
						.. tostring(stats.processed + 1)
						.. "-"
						.. tostring(stats.processed + #chunk)
						.. " of "
						.. tostring(numPhotos)
						.. "..."
				)
			end
			local paths = SearchIndexAPI.exportPhotosForIndexing(chunk, nil, function()
				return progressScope:isCanceled() or not keepRunning
			end)
			for p, path in pairs(paths) do
				exportMemo[p] = path
			end
		end

		local analyzeWorker = function()
			while #photoToProcessStack > 0 do
				if progressScope:isCanceled() then
					break
				end
				if not keepRunning then
					break
				end

				local photo = table.remove(photoToProcessStack, 1)
				if photo ~= nil then
					local filename = photo:getFormattedMetadata("fileName")
					local hashStart = LrDate.currentTime()
					local photoId, photoIdErr = SearchIndexAPI.getPhotoIdForPhoto(photo)
					if photoId then
						log:trace(
							"Using photo_id for "
								.. filename
								.. " (hashing_ms="
								.. tostring(math.floor((LrDate.currentTime() - hashStart) * 1000))
								.. ")"
						)

						local photoOptions = buildPhotoOptions(photo, photoId, options)

						local success, indexResponse

						if useOriginals then
							local originalPath = photo:getRawMetadata("path")
							local isVideo = photo:getRawMetadata("isVideo")
							if isVideo then
								log:trace("Original submission skipped for video " .. filename)
							elseif originalPath and photo:checkPhotoAvailability() then
								if SearchIndexAPI.isLocalBackend() then
									-- Grouped path: fill a group's worth of outcomes on the
									-- first photo that needs one, then consume them one at a
									-- time. A photo the group did not cover (or a group that
									-- failed outright) has no memo and is sent on its own.
									if groupSize > 1 and groupMemo[photo] == nil then
										prefillGroup(photo, photoId)
									end
									local memo = groupMemo[photo]
									if memo ~= nil then
										groupMemo[photo] = nil
										log:trace("Using grouped result for " .. filename)
										success = memo.success
										-- The group already collected its own
										-- request-level warnings; this photo's
										-- go through the same list the
										-- single-photo path writes to.
										if memo.warnings then
											for _, w in ipairs(memo.warnings) do
												table.insert(warningsList, w)
											end
										end
										indexResponse = memo.error
									else
										log:trace("Submitting original by reference for " .. filename)
										success, indexResponse = SearchIndexAPI.analyzeAndIndexPhotoByReference(
											photoId,
											originalPath,
											photoOptions
										)
									end
								else
									log:trace("Uploading original file for " .. filename)
									success, indexResponse =
										SearchIndexAPI.analyzeAndIndexPhoto(photoId, originalPath, photoOptions)
								end
								if not success then
									log:warn(
										"Original-file indexing failed for "
											.. filename
											.. " ("
											.. tostring(indexResponse)
											.. "); falling back to export"
									)
								end
							else
								log:trace("Original file not available for " .. filename .. "; falling back to export")
							end
						end

						if not success then
							-- Export mode renders the next photos with this one, in one
							-- session (see prefillExports). With originals an export is
							-- the exception (a fallback), so it stays a single one.
							if not useOriginals and exportMemo[photo] == nil then
								prefillExports(photo)
							end
							local exportedPhotoPath = exportMemo[photo]
							exportMemo[photo] = nil
							local exportErr
							if exportedPhotoPath == nil then
								exportedPhotoPath, exportErr = SearchIndexAPI.exportPhotoForIndexing(photo)
							end
							if exportedPhotoPath then
								log:trace("Using exported JPEG for " .. filename)
								success, indexResponse =
									SearchIndexAPI.analyzeAndIndexPhoto(photoId, exportedPhotoPath, photoOptions)
								LrFileUtils.delete(exportedPhotoPath)
							else
								-- What a try with the original said, if there was one,
								-- is the better reason only next to this one.
								local originalErr = indexResponse
										and (" (original file: " .. tostring(indexResponse) .. ")")
									or ""
								indexResponse = "Export failed for "
									.. filename
									.. ": "
									.. tostring(exportErr or "unknown error")
									.. originalErr
							end
						end

						if success then
							stats.success = stats.success + 1
							if indexResponse and indexResponse.warnings and #indexResponse.warnings > 0 then
								for _, w in ipairs(indexResponse.warnings) do
									table.insert(warningsList, w)
								end
							end
							if options.onPhotoAnalyzed then
								local okCb, cbErr = LrTasks.pcall(function()
									options.onPhotoAnalyzed(photo, photoId, progressScope)
								end)
								if not okCb then
									log:error(
										"onPhotoAnalyzed callback failed for " .. filename .. ": " .. tostring(cbErr)
									)
									table.insert(warningsList, callbackWarning(filename, cbErr))
								end
							end
						else
							stats.failed = stats.failed + 1
							-- "Unknown" told the user nothing they could act on, and an
							-- empty `indexResponse` never even reached it: "" is truthy.
							local reason = Util.errorText(
								indexResponse,
								"The backend rejected this photo without saying why - see lrgenius-server.log."
							)
							table.insert(errorMessages, reason)
							log:error("Failed to analyze/index photo: " .. filename .. " Error: " .. reason)
						end
					else
						stats.failed = stats.failed + 1
						table.insert(errorMessages, "Could not compute photo ID: " .. tostring(photoIdErr))
						log:error("Failed to compute photo ID for " .. filename .. ": " .. tostring(photoIdErr))
					end

					stats.processed = stats.processed + 1
					table.insert(processedPhotos, photo)
					progressScope:setPortionComplete(stats.processed, numPhotos)
					progressScope:setCaption(
						LOC(
							"$$$/LrGeniusAI/AnalyzeAndIndex/ProcessingPhoto=Processing ^1 successful (^2 total/^3 failed)",
							stats.success,
							numPhotos,
							stats.failed
						)
					)
				else
					log:error("Photo is nil in analyze worker, probably it got deleted in the meantime.")
				end
			end
		end

		-- Start worker threads. The wrapper does what has to happen however a
		-- worker ends: a worker that threw used to skip its own cleanup and
		-- never count itself out, so the loop below waited for it forever.
		for i = 1, maxWorkers do
			LrTasks.startAsyncTask(function()
				local okWorker, workerErr = LrTasks.pcall(analyzeWorker)
				if not okWorker then
					keepRunning = false
					runError = runError or ("Indexing stopped with an error: " .. tostring(workerErr))
					log:error("Analyze worker failed: " .. tostring(workerErr))
				end
				-- A cancelled run leaves exported JPEGs of photos it never reached.
				-- Removed here, by the worker's task, rather than by the caller
				-- after the wait: on cancel the caller stops waiting while an
				-- export may still be finishing.
				for p, path in pairs(exportMemo) do
					exportMemo[p] = nil
					LrTasks.pcall(function()
						LrFileUtils.delete(path)
					end)
				end
				log:trace("Analyze worker thread finished.")
				activeWorkers = activeWorkers - 1
			end)
			log:trace("Started analyze worker #" .. tostring(i))
			activeWorkers = activeWorkers + 1
		end

		-- Monitor workers and server availability

		-- Sleeps, not yields, on every platform: a yield in a waiting loop
		-- keeps the task spinning on Lightroom's thread for the whole run.
		while activeWorkers > 0 do
			if progressScope:isCanceled() then
				break
			end
			LrTasks.sleep(0.1)
		end

		-- Wait for workers to stop in case of server failure
		if not keepRunning then
			while activeWorkers > 0 do
				LrTasks.sleep(0.5)
			end
		end
	end

	if shouldCloseScope then
		progressScope:done()
	end

	if progressScope:isCanceled() then
		return "canceled", stats.processed, stats.failed, processedPhotos
	end

	-- A task that threw ended the run early. The photos it never reached are
	-- failures of this run: a run that died after ten of a hundred photos
	-- used to report success for the ten and say nothing about the rest.
	if runError then
		table.insert(errorMessages, runError)
	end
	local unreached = numPhotos - stats.processed
	if unreached > 0 then
		stats.failed = stats.failed + unreached
		stats.processed = stats.processed + unreached
		table.insert(
			errorMessages,
			string.format(
				runError
						and "%d photo(s) were not indexed because the run stopped early. Run Analyze & Index on them again."
					or "%d photo(s) were not indexed because Lightroom did not export them. Videos cannot be indexed; for photos, check that the original or a smart preview is available.",
				unreached
			)
		)
	end

	local status, combinedError, combinedWarnings = SearchIndexAPI.summarizeRun(stats, errorMessages, warningsList)
	return status, stats.processed, stats.failed, processedPhotos, combinedError, combinedWarnings
end

---
-- Imports metadata from the Lightroom catalog into the backend index.
-- @param photosToProcess table Array of LrPhoto.
-- @param progressScope LrProgressScope Progress scope for UI updates.
-- @param closeProgressScope boolean|nil When false, does not call :done() on the scope (caller must close).
-- @param updateProgress boolean|nil When false, does not write to the scope's caption or portion-complete.
--                Use when sharing a scope with an outer loop that already tracks progress (e.g. the
--                per-photo onPhotoAnalyzed callback in analyzeAndIndexSelectedPhotos). Cancellation
--                is still honoured. Default: true (preserves legacy behaviour).
-- @return string status, number processed, number failed, string|nil why the
--         failed ones failed (deduplicated and capped), for the caller's dialog.
--
function SearchIndexAPI.importMetadataFromCatalog(photosToProcess, progressScope, closeProgressScope, updateProgress)
	local numPhotos = #photosToProcess
	if numPhotos == 0 then
		return "success", 0, 0
	end

	if not SearchIndexAPI.pingServer() then
		return "allfailed",
			numPhotos,
			numPhotos,
			"The backend server did not answer. Check that it is running (Plug-in Manager > LrGeniusAI), then try again."
	end

	-- Why photos failed. The counts alone told the user that something went
	-- wrong but not what, while the reason went to the log.
	local errorMessages = {}

	local shouldCloseScope = (closeProgressScope ~= false)
	local shouldUpdateProgress = (updateProgress ~= false)

	if shouldUpdateProgress then
		progressScope:setCaption(LOC("$$$/LrGeniusAI/ImportMetadata/ProgressTitle=Importing metadata for photos..."))
		progressScope:setPortionComplete(0, numPhotos)
	end

	local stats = { processed = 0, success = 0, failed = 0 }
	local batchSize = 50 -- Send metadata in batches
	local metadataBatch = {}

	for i, photo in ipairs(photosToProcess) do
		if photo ~= nil then
			if progressScope:isCanceled() then
				break
			end

			local photoId = SearchIndexAPI.getPhotoIdForPhoto(photo)
			local metadata = {
				photo_id = photoId,
				caption = photo:getFormattedMetadata("caption"),
				title = photo:getFormattedMetadata("title"),
				keywords = MetadataManager.getPhotoKeywordHierarchy(photo),
				alt_text = photo:getFormattedMetadata("altTextAccessibility"),
			}
			if type(metadata.photo_id) ~= "string" or metadata.photo_id == "" then
				-- Counted as processed at the end of the loop, like every photo.
				stats.failed = stats.failed + 1
				log:error(
					"Skipping metadata import for photo due to missing photo_id: "
						.. (photo:getFormattedMetadata("fileName") or "unknown")
				)
				table.insert(errorMessages, "Some photos have no photo ID, so their metadata was not imported.")
			else
				table.insert(metadataBatch, metadata)
			end

			if #metadataBatch > 0 and (#metadataBatch >= batchSize or i == numPhotos) then
				local importBody = { metadata_items = metadataBatch }
				local importCid = SearchIndexAPI.catalogIdForRequests()
				if importCid then
					importBody.catalog_id = importCid
				end
				local response, requestErr =
					SearchIndexAPI._request("POST", SearchIndexAPI.url("IMPORT_METADATA"), importBody)
				if response ~= nil and response.status == "processed" then
					local batchFailed = math.min(tonumber(response.failure_count) or 0, #metadataBatch)
					stats.success = stats.success + #metadataBatch - batchFailed
					if batchFailed > 0 then
						stats.failed = stats.failed + batchFailed
						table.insert(
							errorMessages,
							"The backend could not store the metadata of some photos (see lrgenius-server.log)."
						)
					end
				else
					stats.failed = stats.failed + #metadataBatch
					local reason = (response and response.error)
						or requestErr
						or "the backend gave no reason (see lrgenius-server.log)"
					log:error("Failed to import metadata batch: " .. tostring(reason))
					table.insert(errorMessages, "Metadata could not be imported: " .. tostring(reason))
				end
				metadataBatch = {} -- Clear the batch
			end

			stats.processed = stats.processed + 1
			if shouldUpdateProgress then
				progressScope:setPortionComplete(stats.processed, numPhotos)
				progressScope:setCaption(
					LOC(
						"$$$/LrGeniusAI/ImportMetadata/Processing=Importing metadata... ^1/^2 (^3 failed)",
						stats.processed,
						numPhotos,
						stats.failed
					)
				)
			end
		else
			log:error("Photo is nil in importMetadataFromCatalog, probably it got deleted in the meantime.")
		end
	end

	if shouldCloseScope then
		progressScope:done()
	end

	if progressScope:isCanceled() then
		return "canceled", stats.processed, stats.failed, SearchIndexAPI.condenseMessages(errorMessages)
	end

	local status
	if stats.failed == 0 then
		status = "success"
	elseif stats.failed >= stats.processed and stats.processed > 0 then
		status = "allfailed"
	else
		status = "somefailed"
	end

	return status, stats.processed, stats.failed, SearchIndexAPI.condenseMessages(errorMessages)
end
