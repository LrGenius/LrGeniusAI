-- lrgenius-server API Wrapper
-- Provides functions to interact with the lrgenius-server backend (Rust).
--
-- SearchIndexAPI is one table built by several files. This one is the core
-- every area needs: the backend's address and access token, the ENDPOINTS
-- table, the request functions, and how a run's messages are condensed. The
-- areas are in API<Area>.lua (APIIndexing, APICatalog, APIModels, ...), which
-- add their functions to the table; Init.lua loads them right after this file.
--
-- Members with a leading underscore are for those files only. They are members
-- rather than locals so that a file looks them up on every call, and reloading
-- this one (reload_plugin_modules) leaves no old copy behind.

SearchIndexAPI = {}

function SearchIndexAPI._getBaseUrl()
	local url = (prefs and prefs.backendServerUrl) and prefs.backendServerUrl or ""
	url = url:gsub("^%s*(.-)%s*$", "%1") -- trim whitespace
	if url == "" then
		return "http://127.0.0.1:19819"
	end
	-- Ensure URL has protocol
	if not url:match("^https?://") then
		url = "http://" .. url
	end
	-- Remove trailing slash for consistency
	url = url:gsub("/+$", "")
	return url
end

--- Where AI agents connect: the backend's MCP endpoint.
function SearchIndexAPI.mcpUrl()
	return SearchIndexAPI._getBaseUrl() .. "/mcp"
end

function SearchIndexAPI.isLocalBackend()
	local url = SearchIndexAPI._getBaseUrl()
	return url:match("^https?://127%.0%.0%.1:") or url:match("^https?://localhost:")
end

-- The backend's access token: every request but a handful (/ping, /version,
-- the browser pages' HTML) carries it as a bearer token, or the backend
-- refuses it (server-rs/crates/lrg-api/src/api_auth.rs).
--
-- A backend on this computer keeps it in a file only this user can read, at
-- the path below — the same one `lrg_common::api_token::token_dir` builds.
-- Reading it is how the plug-in proves it runs as the same user, so nobody
-- types anything. A backend elsewhere (another computer, a Docker container)
-- has its file there; the user pastes its token into the "Advanced: LrGeniusAI service"
-- settings, from `geniusai-server token`.

function SearchIndexAPI.localTokenFilePath()
	local home = LrPathUtils.getStandardFilePath("home")
	local parts = WIN_ENV and { "AppData", "Local", "LrGeniusAI", "api-token" }
		or { "Library", "Application Support", "LrGeniusAI", "api-token" }
	local path = home
	for _, part in ipairs(parts) do
		path = LrPathUtils.child(path, part)
	end
	return path
end

-- Read once, then kept: the file only changes when someone makes a new
-- token, and a refused request reads it again (forgetLocalToken).
local localTokenCache = nil

local function readLocalToken()
	if localTokenCache ~= nil then
		return localTokenCache
	end
	local path = SearchIndexAPI.localTokenFilePath()
	if LrFileUtils.exists(path) ~= "file" then
		return nil
	end
	local ok, text = LrTasks.pcall(LrFileUtils.readFile, path)
	local token = ok and type(text) == "string" and text:match("^%s*(.-)%s*$") or ""
	if token == "" then
		return nil
	end
	localTokenCache = token
	return token
end

local function forgetLocalToken()
	local had = localTokenCache ~= nil
	localTokenCache = nil
	return had
end

--- Forgets the token read from the file. For specs.
function SearchIndexAPI._forgetLocalToken()
	forgetLocalToken()
end

--- The token to send, or nil when there is none to send (an old backend that
--- has none needs none).
function SearchIndexAPI.backendToken()
	if SearchIndexAPI.isLocalBackend() then
		local token = readLocalToken()
		if token then
			return token
		end
	end
	-- A remote backend, or a "local" address that is really a container's
	-- port: the token the user entered.
	local entered = Secrets.getBackendToken()
	if entered ~= "" then
		return entered
	end
	return nil
end

--- `headers` plus the access token, unless the caller already sends an
--- Authorization header of its own (the chat sends the agent token).
function SearchIndexAPI._withAuthHeader(headers)
	local out = {}
	for _, header in ipairs(headers or {}) do
		if tostring(header.field):lower() == "authorization" then
			return headers
		end
		out[#out + 1] = header
	end
	local token = SearchIndexAPI.backendToken()
	if token then
		out[#out + 1] = { field = "Authorization", value = "Bearer " .. token }
	end
	return out
end

--- Whether the backend refused a request for want of the right token.
local function isTokenRefusal(status, body)
	return status == 403 and type(body) == "table" and body.error_code == "api_token"
end

--- What to tell the user when the backend refuses the token: what to do about
--- it, which depends on where the backend runs.
function SearchIndexAPI.tokenRefusedMessage()
	local paste =
		"paste what it prints under Plug-in Manager → LrGeniusAI → Advanced: LrGeniusAI service → Access token."
	if SearchIndexAPI.isLocalBackend() then
		local path = SearchIndexAPI.localTokenFilePath()
		if LrFileUtils.exists(path) ~= "file" then
			return "The backend refused LrGeniusAI: it wants its access token, and there is none in "
				.. path
				.. ". If the backend runs in Docker, run `docker exec geniusai-server /app/geniusai-server token` and "
				.. paste
				.. " Otherwise quit and reopen Lightroom, so the backend starts again and writes the file."
		end
		return "The backend did not accept the access token in "
			.. path
			.. ". If a new token was made, quit and reopen Lightroom so the backend uses it too. "
			.. "If the backend is newer than this plug-in, update the plug-in."
	end
	return "The backend at "
		.. SearchIndexAPI._getBaseUrl()
		.. " wants its access token. On the computer it runs on, run `geniusai-server token` "
		.. "(in Docker: `docker exec geniusai-server /app/geniusai-server token`) and "
		.. paste
end

-- Whether the names Lightroom's face recognition put on a photo may be sent
-- with this request.
--
-- A caller that asked the user -- the Tag & Describe dialog has the checkbox
-- -- passes the answer in `options.submit_face_tags`. Any other caller (the AI
-- edit task, an automated test) says nothing, and then the saved preference
-- decides: unticking the box in the one dialog that owns it must not be undone
-- by a task that never asks. Only an explicit `false` turns the names off, so
-- a missing preference still sends them, which is what every install did
-- before the switch existed (issue #321).
function SearchIndexAPI.wantsFaceNames(options)
	if options ~= nil and options.submit_face_tags ~= nil then
		return options.submit_face_tags ~= false
	end
	return not (prefs ~= nil and prefs.submitFaceNames == false)
end

---
-- The in-process model's tuning from Plug-in Manager (context size, photos in
-- parallel, layers on the GPU) as request fields, for every request that may
-- load that model. Remote providers ignore them.
--
-- The server loads the model with what the request names and falls back to its
-- own defaults for what it does not. The upload route (`/v1/index/photos`,
-- what every exported JPEG goes through) never sent them, so indexing ran on
-- an 8192-token context whatever was set here — and a run that mixed it with
-- `/v1/index/photos/by-path` reloaded the model each time the two alternated
-- (issue #490). Every caller takes them from here so no route can drift again.
--
-- @return table { llm_n_ctx, llm_n_parallel, llm_gpu_layers }, each a string
--   or nil when unset.
function SearchIndexAPI.localEngineFields()
	local function field(value)
		return value ~= nil and tostring(value) or nil
	end
	return {
		llm_n_ctx = field(prefs and prefs.llmContextSize),
		llm_n_parallel = field(prefs and prefs.llmParallel),
		llm_gpu_layers = field(prefs and prefs.llmGpuLayers),
	}
end

-- The same fields as multipart parts.
function SearchIndexAPI._appendLocalEngineChunks(mimeChunks)
	-- In a fixed order: `pairs` would send them differently each time.
	local fields = SearchIndexAPI.localEngineFields()
	for _, name in ipairs({ "llm_n_ctx", "llm_n_parallel", "llm_gpu_layers" }) do
		if fields[name] ~= nil then
			table.insert(mimeChunks, { name = name, value = fields[name] })
		end
	end
end

-- Backend paths, grouped by domain. Everything lives under `/v1` except the
-- five-path bootstrap contract below, which is deliberately unversioned: a
-- plug-in that updates ahead of its backend still has to reach `/ping`,
-- `/version`, `/version/check` and `/shutdown` on the *old* binary, and post to
-- `/update/apply` there, to pull the install forward. Version those and a
-- half-updated machine could not repair itself.
--
-- Build request URLs with `SearchIndexAPI.url(KEY, ...)` rather than
-- concatenating -- it URL-encodes any id segments you pass.
local ENDPOINTS = {
	-- Unversioned bootstrap contract. Do not move these.
	PING = "/ping",
	VERSION = "/version",
	VERSION_CHECK = "/version/check",
	SHUTDOWN = "/shutdown",
	UPDATE_APPLY = "/update/apply",

	-- Server lifecycle and introspection
	UNLOAD = "/v1/server/unload",
	RESTART = "/v1/server/restart",
	HEALTH = "/v1/server/health",
	LOG_LEVEL = "/v1/server/log-level",
	LOGS = "/v1/server/logs",
	LOGS_RAW = "/v1/server/logs", -- suffix /<log_type>/raw
	INITIALIZE = "/v1/db/bind",

	-- Database
	STATS = "/v1/db/stats",
	DB_BACKUP = "/v1/db/backups",

	-- Stored photo records
	GET_PHOTO_DATA = "/v1/photos/lookup",
	GET_IDS = "/v1/photos/ids",
	REMOVE_METADATA = "/v1/photos/metadata/remove",
	IMPORT_METADATA = "/v1/photos/metadata/import",
	SYNC_CLAIM = "/v1/photos/catalogs/claim",
	SYNC_CLEANUP = "/v1/photos/catalogs/cleanup",
	-- The search page's per-photo preview: which indexed photos lack one, and
	-- storing one for a photo that is already indexed.
	THUMBNAIL = "/v1/photos/thumbnail",
	THUMBNAILS_MISSING = "/v1/photos/thumbnails/missing",

	-- Indexing pipeline
	INDEX = "/v1/index/photos",
	INDEX_BY_REFERENCE = "/v1/index/photos/by-path",
	CHECK_UNPROCESSED = "/v1/index/unprocessed",

	-- Search and culling
	SEARCH = "/v1/search",
	SEARCH_HISTORY = "/v1/search/history",
	SEARCH_PREPARE = "/v1/search/prepare",
	SEARCH_GENRES = "/v1/search/genres",
	FIND_SIMILAR = "/v1/search/similar",
	GROUP_SIMILAR = "/v1/cull/groups",
	CULL = "/v1/cull/grade",
	CULL_TASTE = "/v1/cull/taste",

	-- Faces and persons
	FACES_DETECT = "/v1/faces/detect",
	FACES_QUERY = "/v1/faces/search",
	FACES_CLUSTER = "/v1/faces/cluster",
	FACES_PERSONS = "/v1/faces/persons",
	FACES_PERSON_PHOTOS = "/v1/faces/persons", -- suffix /<id>/photos
	-- Which network makes face identities (FaceNet or AuraFace), and the
	-- AuraFace download.
	FACE_RECOGNIZER = "/v1/faces/recognizer",
	FACE_RECOGNIZER_DOWNLOADS = "/v1/faces/recognizer/downloads",

	-- AI develop edits and the style-training corpus
	EDIT = "/v1/edit/recipe",
	EDIT_BASE64 = "/v1/edit/recipe/base64",
	STYLE_EDIT = "/v1/edit/style",
	EDIT_SCORE = "/v1/edit/score",
	EDIT_SESSIONS = "/v1/edit/sessions", -- suffix /<session_id>/render; DELETE /<session_id>
	TRAINING_ADD = "/v1/edit/training",
	TRAINING_LIST = "/v1/edit/training",
	TRAINING_CLEAR = "/v1/edit/training", -- DELETE /v1/edit/training (all)
	TRAINING_DELETE = "/v1/edit/training", -- suffix /<photo_id>
	TRAINING_STATS = "/v1/edit/training/stats",
	TRAINING_COUNT = "/v1/edit/training/count",

	-- Keyword clustering
	KEYWORDS_CLUSTER_START = "/v1/keywords/clusters/jobs",
	KEYWORDS_APPLY_MERGES = "/v1/keywords/merges",

	-- Async jobs. Enqueueing belongs to the domain that starts the work; every
	-- such response carries a `poll_url` alongside its `job_id`, and this is
	-- where it points.
	JOB_STATUS = "/v1/jobs", -- suffix /<job_id>

	-- Local ML model assets
	CLIP_STATUS = "/v1/models/clip",
	START_CLIP_DOWNLOAD = "/v1/models/clip/downloads",
	STATUS_CLIP_DOWNLOAD = "/v1/models/clip/downloads",
	BIOCLIP_STATUS = "/v1/models/bioclip",
	START_BIOCLIP_DOWNLOAD = "/v1/models/bioclip/downloads",
	STATUS_BIOCLIP_DOWNLOAD = "/v1/models/bioclip/downloads",
	ASSETS_STATUS = "/v1/models/assets",
	START_ASSETS_DOWNLOAD = "/v1/models/assets/downloads",
	STATUS_ASSETS_DOWNLOAD = "/v1/models/assets/downloads",

	-- LLM providers and the local engine
	MODELS = "/v1/llm/providers/models",
	LLM_CATALOG = "/v1/llm/catalog",
	LLM_STATUS = "/v1/llm/status",
	START_LLM_DOWNLOAD = "/v1/llm/downloads",
	STATUS_LLM_DOWNLOAD = "/v1/llm/downloads",
	CHECK_LLM_DOWNLOAD = "/v1/llm/downloads/check",

	-- Species links
	SPECIES_LINKS = "/v1/species/links",

	-- Browser UI: the pages the plugin opens instead of building them in
	-- LrView, and the queue they hand catalog work back through.
	UI_PEOPLE = "/v1/ui/people",
	CUSTOM_FIELDS = "/v1/custom-fields",
	UI_CUSTOM_FIELDS = "/v1/ui/custom-fields",
	UI_SEARCH = "/v1/ui/search",
	UI_SEARCH_CONTEXT = "/v1/ui/search/context",
	UI_ACTIONS = "/v1/ui/actions",

	-- The agent chat (TaskChat.lua): opening a session takes the agent token;
	-- the page it returns talks to the backend on its own after that.
	CHAT_SESSIONS = "/v1/chat/sessions",

	-- The agent bridge (see AgentBridge.lua): the plugin registers, claims
	-- commands an AI agent queued through the backend's MCP endpoint, and
	-- answers them.
	AGENT_BRIDGE = "/v1/agent/bridge",
	AGENT_COMMANDS = "/v1/agent/commands", -- suffix /<id>/result, /<id>/progress
}

--- The two generation settings for a request: the caller's value, else the
--- saved setting, else the default. Each provider uses only one of them (see
--- AiProviders.appliesTemperature); both are always sent and the backend
--- picks, so a request never depends on the plug-in knowing every model.
function SearchIndexAPI._temperatureFor(options)
	return tostring(options.temperature or (prefs and prefs.temperature) or Defaults.defaultTemperature)
end

function SearchIndexAPI._reasoningEffortFor(options)
	return options.reasoning_effort or (prefs and prefs.reasoningEffort) or Defaults.defaultReasoningEffort
end

--- Appends the catalog's location fields to a multipart request.
---
--- Shared by both upload transports, and skipped field by field: a photo the
--- catalog knows no city for must not arrive with an empty one, because an
--- empty string still counts as "a place is known" and would stop the backend
--- from looking one up from the coordinates.
---
--- @param mimeChunks table The multipart chunk list, appended to in place.
--- @param options table The photo's request options.
function SearchIndexAPI._appendLocationChunks(mimeChunks, options)
	local textFields = {
		"location_sublocation",
		"location_city",
		"location_state",
		"location_country",
		"location_country_code",
	}
	for _, field in ipairs(textFields) do
		local value = options[field]
		if type(value) == "string" and value ~= "" then
			table.insert(mimeChunks, { name = field, value = value })
		end
	end
	for _, field in ipairs({ "gps_latitude", "gps_longitude" }) do
		if type(options[field]) == "number" then
			table.insert(mimeChunks, { name = field, value = tostring(options[field]) })
		end
	end
end

--- Builds an absolute backend URL for an `ENDPOINTS` key.
---
--- Extra arguments are appended as path segments and URL-encoded, so ids that
--- contain slashes, spaces or `#` survive the trip. `photo_id` in particular is
--- a file path on the training routes, which is exactly why hand-concatenating
--- these was wrong.
---
--- @param key string a key of `ENDPOINTS`
--- @param ... string|number path segments to append
--- @return string
function SearchIndexAPI.url(key, ...)
	local path = ENDPOINTS[key]
	if path == nil then
		error("SearchIndexAPI.url: unknown endpoint key " .. tostring(key), 2)
	end
	local url = SearchIndexAPI._getBaseUrl() .. path
	for _, segment in ipairs({ ... }) do
		url = url .. "/" .. SearchIndexAPI._urlEncode(tostring(segment))
	end
	return url
end

-- Returns a string safe for logging; never passes a table to tostring (avoids "table: 0x...").
local function httpStatusForLog(status, hdrs)
	if type(status) == "number" then
		return tostring(status)
	end
	if type(hdrs) == "number" then
		return tostring(hdrs)
	end
	if type(hdrs) == "table" then
		local s = hdrs.status or hdrs.statusCode
		if type(s) == "number" then
			return tostring(s)
		end
		if type(s) == "string" then
			return s
		end
	end
	return "unknown"
end

-- Flattens whatever LrHttp handed back as `hdrs` into a readable string.
--
-- On a transport-level failure LrHttp reports no status and puts the reason in
-- a nested sub-table here. _request already unpacked that; _requestMultipart
-- did not, so every dropped or timed-out upload reached the user as the bare
-- "API request failed. HTTP status: unknown" with the cause discarded.
local function describeHeaders(hdrs)
	if type(hdrs) == "string" then
		return hdrs
	end
	if type(hdrs) ~= "table" then
		return nil
	end
	local parts = {}
	for k, v in pairs(hdrs) do
		local vStr
		if type(v) == "table" then
			local inner = {}
			for ik, iv in pairs(v) do
				table.insert(inner, tostring(ik) .. "=" .. tostring(iv))
			end
			vStr = #inner > 0 and ("{" .. table.concat(inner, ", ") .. "}") or "{}"
		else
			vStr = tostring(v)
		end
		table.insert(parts, tostring(k) .. "=" .. vStr)
	end
	if #parts == 0 then
		return nil
	end
	return table.concat(parts, ", ")
end

local function sanitizeForLog(s)
	if type(s) ~= "string" then
		return tostring(s)
	end
	return (s:gsub("[^\t\n\r\32-\126]", "?"))
end

-- The route of a request, for the log: no address, and no query, which carries
-- paths and search terms.
local function routeForLog(url)
	return (tostring(url):gsub("%?.*$", ""):gsub("^%a+://[^/]+", ""))
end

local function msSince(startedAt)
	local now = LrDate.currentTime()
	if type(startedAt) ~= "number" or type(now) ~= "number" then
		return "?"
	end
	return string.format("%.0f", (now - startedAt) * 1000)
end

-- Asked every few seconds while a page or a job is open; a line for each would
-- bury the rest of a detailed log.
local function isPoll(method, route)
	return method == "GET" and (route == ENDPOINTS.UI_ACTIONS or route:find(ENDPOINTS.JOB_STATUS, 1, true) == 1)
end

-- Every request is logged here, once: a failed one with its route, how long it
-- took and the reason, so callers need not log what they return. `quiet` is
-- for callers that expect failures (the agent bridge looking for a backend).
local function logRequest(method, url, startedAt, failure, quiet)
	local route = routeForLog(url)
	if failure then
		local line = method .. " " .. route .. " failed after " .. msSince(startedAt) .. " ms: " .. tostring(failure)
		if quiet then
			log:trace(line)
		else
			log:error(line)
		end
	elseif not quiet and not isPoll(method, route) then
		log:trace(method .. " " .. route .. " answered in " .. msSince(startedAt) .. " ms")
	end
end

---
-- Unified function to analyze and index photos with metadata and embeddings.
-- Replaces the old separate analyze and index workflows.
-- @param photoId string The ID of the photo.
-- @param filename string The filename of the photo.
-- @param jpeg string The JPEG data of the photo.
-- @param options table Optional parameters for the analysis:
--   - tasks table: Array of tasks to perform (default: {"embeddings", "metadata", "quality"})
--   - provider string: AI provider to use (default: "qwen")
--   - language string: Language for generated content (default: "English")
--   - temperature number: Temperature for local models (default: Defaults.defaultTemperature)
--   - reasoning_effort string: Analysis depth for cloud models, "low"/"medium"/"high" (default: "low")
--   - generate_keywords boolean: Generate keywords (default: true)
--   - generate_caption boolean: Generate caption (default: true)
--   - generate_title boolean: Generate title (default: true)
--   - generate_alt_text boolean: Generate alt text (default: false)
--   - submit_gps boolean: Include the photo's location in the AI context (default: true)
--   - submit_keywords boolean: Submit existing keywords (default: false)
--   - existing_keywords table: Array of existing keywords (no face tags)
--   - existing_face_tags table: Array of names Lightroom face recognition tagged
--   - submit_folder_names boolean: Submit folder names (default: false)
--   - folder_names string: Folder path
--   - user_context string: Additional context for the photo
-- @return boolean success, table|string response - Returns success status and response data or error message
--
-- No task calls this any more: AI Edit runs on the style engine
-- (`SearchIndexAPI.styleEdit`) alone. `/v1/edit/recipe` and `/v1/edit/recipe/base64` are still
-- served by the backend, so this wrapper stays as the way back to the
-- prompt-driven LLM edit rather than being deleted with it.
---
-- Reduces a run's raw tallies into the status + message pair the Task layer shows.
--
-- Extracted from analyzeAndIndexSelectedPhotos so the dedup/cap rules can be
-- tested directly; they are what decides whether a user hears about a problem
-- at all.
--
-- Both lists are deduplicated (a run-wide cause otherwise repeats once per
-- photo) and capped, and the cap *counts* what it hides rather than dropping
-- it silently — "show a handful and count the rest" per the escalation rules
-- in AGENTS.md. Warnings previously had no cap at all, so a large run could
-- produce a dialog thousands of lines long; errors were capped at 5 but said
-- nothing about the remainder.
--
-- @param stats table { processed = number, failed = number }
-- @param errorMessages table Array of raw error strings.
-- @param warningsList table Array of raw warning strings.
-- @return string status "success" | "somefailed" | "allfailed"
-- @return string|nil combinedError
-- @return string|nil combinedWarnings
function SearchIndexAPI.summarizeRun(stats, errorMessages, warningsList)
	local status
	if stats.failed == 0 then
		status = "success"
	elseif stats.failed >= stats.processed and stats.processed > 0 then
		status = "allfailed"
	else
		status = "somefailed"
	end

	return status, SearchIndexAPI.condenseMessages(errorMessages), SearchIndexAPI.condenseMessages(warningsList)
end

-- How many distinct messages a summary shows before it starts counting.
local MAX_SUMMARY_MESSAGES = 5

---
-- Deduplicates a message list, keeps the first few, and counts the remainder.
--
-- @param messages table|nil Array of strings.
-- @return string|nil nil when there is nothing to report.
function SearchIndexAPI.condenseMessages(messages)
	if type(messages) ~= "table" or #messages == 0 then
		return nil
	end
	local seen = {}
	local unique = {}
	for _, msg in ipairs(messages) do
		local text = tostring(msg)
		if not seen[text] then
			seen[text] = true
			table.insert(unique, text)
		end
	end
	if #unique == 0 then
		return nil
	end

	local shown = {}
	for i = 1, math.min(#unique, MAX_SUMMARY_MESSAGES) do
		table.insert(shown, unique[i])
	end
	local hidden = #unique - #shown
	if hidden > 0 then
		table.insert(shown, LOC("$$$/LrGeniusAI/common/AndNMore=...and ^1 more", tostring(hidden)))
	end
	return table.concat(shown, "\n")
end

---
-- Builds a URL with optional query parameters. Encodes the values, so callers
-- pass them as they are.
--
function SearchIndexAPI._buildUrlWithParams(baseUrl, params)
	local queryParts = {}
	for key, value in pairs(params) do
		if value ~= nil then
			table.insert(queryParts, key .. "=" .. SearchIndexAPI._urlEncode(value))
		end
	end

	if #queryParts > 0 then
		return baseUrl .. "?" .. table.concat(queryParts, "&")
	else
		return baseUrl
	end
end

function SearchIndexAPI.isBackendOnLocalhost()
	local url = SearchIndexAPI._getBaseUrl()
	return not not (url:match("^https?://127%.0%.0%.1") or url:match("^https?://localhost"))
end

function SearchIndexAPI._getServerControlDir()
	-- Backend writes pid/OK/lock files next to the catalog.
	return LrPathUtils.parent(LrApplication.activeCatalog():getPath())
end

function SearchIndexAPI._getDbPath()
	local custom = prefs.dbStoragePath
	if custom and custom:gsub("^%s*(.-)%s*$", "%1") ~= "" then
		return LrPathUtils.child(custom:gsub("^%s*(.-)%s*$", "%1"), "lrgenius.db")
	end
	return LrPathUtils.child(SearchIndexAPI._getServerControlDir(), "lrgenius.db")
end

function SearchIndexAPI._requestMultipart(url, mimeChunks, timeout)
	-- Mirror _request's auto-bind so multipart endpoints also recover after a
	-- backend restart. Multipart doesn't carry a JSON body, so use the query
	-- string — the server's middleware reads either form.
	if SearchIndexAPI.isLocalBackend() and not url:match("[?&]db_path=") then
		local dbPath = SearchIndexAPI._getDbPath()
		if dbPath then
			local sep = url:find("?", 1, true) and "&" or "?"
			url = url .. sep .. "db_path=" .. SearchIndexAPI._urlEncode(dbPath)
		end
	end

	local startedAt = LrDate.currentTime()
	local result, hdrs = LrHttp.postMultipart(url, mimeChunks, SearchIndexAPI._withAuthHeader(), timeout)

	-- hdrs kann Tabelle mit .status oder (in einigen LR-Versionen) direkt die Status-Nummer sein
	local status = (type(hdrs) == "number") and hdrs or (type(hdrs) == "table" and hdrs.status) or nil
	if status ~= nil and status >= 200 and status < 300 then
		if result and #result > 0 then
			local ok, decodedOrErr = LrTasks.pcall(function()
				return JSON:decode(result)
			end)
			if not ok then
				logRequest("POST", url, startedAt, "the answer is not valid JSON: " .. tostring(decodedOrErr))
				return nil, "Invalid JSON response from server"
			end
			logRequest("POST", url, startedAt)
			return decodedOrErr
		end
		logRequest("POST", url, startedAt)
		return {} -- Return an empty table for successful but empty responses
	else
		local err_msg = "API request failed. HTTP status: " .. httpStatusForLog(status, hdrs)
		if result and #result > 0 then
			local ok, decoded_err = LrTasks.pcall(function()
				return JSON:decode(result)
			end)
			if ok and isTokenRefusal(status, decoded_err) then
				-- Read the file again next time; a new token may be there.
				forgetLocalToken()
				err_msg = SearchIndexAPI.tokenRefusedMessage()
			elseif ok and type(decoded_err) == "table" and not Util.nilOrEmpty(decoded_err.error) then
				err_msg = err_msg .. " - " .. decoded_err.error
			else
				err_msg = err_msg .. " Response: " .. tostring(result)
			end
		elseif type(status) ~= "number" then
			-- No body and no status: the request never completed. Whatever
			-- LrHttp knows about why is in `hdrs`, and it is all the user gets.
			local detail = describeHeaders(hdrs)
			if detail then
				err_msg = err_msg .. " - " .. detail
			end
		end
		logRequest("POST", url, startedAt, err_msg)
		return nil, err_msg
	end
end

-- Percent-encodes a string for safe inclusion in a URL query value.
function SearchIndexAPI._urlEncode(s)
	if s == nil then
		return ""
	end
	return (tostring(s):gsub("([^A-Za-z0-9._~-])", function(c)
		return string.format("%%%02X", string.byte(c))
	end))
end

local requestOnce = function(method, url, body, timeout, options)
	options = options or {}

	-- Auto-inject db_path so the backend can transparently re-bind after a
	-- crash/restart that wiped its in-memory DB_PATH. Only for local backends
	-- (a remote backend manages its own db_path via argv/env). Skip if the
	-- caller already supplied db_path (e.g. /v1/db/bind itself).
	if SearchIndexAPI.isLocalBackend() then
		local dbPath = SearchIndexAPI._getDbPath()
		if dbPath then
			if method == "GET" then
				if not url:match("[?&]db_path=") then
					local sep = url:find("?", 1, true) and "&" or "?"
					url = url .. sep .. "db_path=" .. SearchIndexAPI._urlEncode(dbPath)
				end
			else
				if type(body) ~= "table" then
					body = {}
				end
				if body.db_path == nil then
					body.db_path = dbPath
				end
			end
		end
	end

	local result, hdrs
	local bodyString = (body and type(body) == "table") and JSON:encode(body) or nil

	-- `options.headers`: extra request headers, { { field = ..., value = ... } }.
	local extraHeaders = SearchIndexAPI._withAuthHeader(type(options.headers) == "table" and options.headers or {})

	local startedAt = LrDate.currentTime()
	local ok, err = LrTasks.pcall(function()
		if method == "GET" then
			local getHeaders = (#extraHeaders > 0) and extraHeaders or nil
			if timeout ~= nil then
				result, hdrs = LrHttp.get(tostring(url), getHeaders, timeout)
			elseif getHeaders then
				result, hdrs = LrHttp.get(tostring(url), getHeaders)
			else
				result, hdrs = LrHttp.get(tostring(url))
			end
		else
			local postHeaders = { { field = "Content-Type", value = "application/json" } }
			for _, header in ipairs(extraHeaders) do
				postHeaders[#postHeaders + 1] = header
			end
			result, hdrs = LrHttp.post(tostring(url), bodyString or "", postHeaders, method, timeout)
		end
	end)

	if not ok then
		logRequest(method, url, startedAt, "network error: " .. tostring(err))
		return nil, tostring(err)
	end

	local status = (type(hdrs) == "number") and hdrs or (type(hdrs) == "table" and hdrs.status) or nil
	if status ~= nil and status >= 200 and status < 300 then
		if options.raw then
			logRequest(method, url, startedAt, nil, options.quiet)
			return result, hdrs
		end
		if result and #result > 0 then
			local ok2, decoded = LrTasks.pcall(JSON.decode, JSON, result)
			if ok2 and decoded ~= nil then
				logRequest(method, url, startedAt, nil, options.quiet)
				return decoded
			elseif ok2 then
				logRequest(method, url, startedAt, "the answer is an empty JSON body")
				return nil, "The backend returned an empty JSON body."
			else
				local snippet = sanitizeForLog(tostring(result):sub(1, 1000))
				logRequest(
					method,
					url,
					startedAt,
					"the answer is not valid JSON: " .. tostring(decoded) .. " | It starts: " .. snippet
				)
				return nil, "JSON decode failed: " .. tostring(decoded)
			end
		end
		logRequest(method, url, startedAt, nil, options.quiet)
		return {}
	else
		local statusStr = httpStatusForLog(status, hdrs)
		local errorBody = nil
		local err_msg
		if status == nil then
			local urlFixed = tostring(url):gsub("%?.*", "")
			err_msg = "API request failed (no response). URL: " .. urlFixed
			if type(hdrs) == "string" and hdrs ~= "" then
				err_msg = err_msg .. " - error: " .. hdrs
			else
				local detail = describeHeaders(hdrs)
				if detail then
					err_msg = err_msg .. " - hdrs: " .. detail
				end
			end
		else
			err_msg = "API request failed. HTTP status: " .. statusStr
			if result and #result > 0 then
				local ok2, decoded_err = LrTasks.pcall(JSON.decode, JSON, result)
				if ok2 and type(decoded_err) == "table" and not Util.nilOrEmpty(decoded_err.error) then
					err_msg = err_msg .. " - " .. decoded_err.error
					errorBody = decoded_err
				else
					err_msg = err_msg .. " Response: " .. sanitizeForLog(tostring(result):sub(1, 400))
				end
			end
		end
		logRequest(method, url, startedAt, err_msg, options.quiet)
		-- The status and the decoded error body ride along for callers that
		-- branch on them (the agent bridge re-registers on a 401); everyone
		-- else reads two values as before.
		return nil, err_msg, status, errorBody
	end
end

function SearchIndexAPI._request(method, url, body, timeout, options)
	local result, err, status, errorBody = requestOnce(method, url, body, timeout, options)
	if result == nil and isTokenRefusal(status, errorBody) then
		-- The token read earlier may be stale (a new one was made since):
		-- read the file again and try once more.
		if forgetLocalToken() and SearchIndexAPI.backendToken() then
			result, err, status, errorBody = requestOnce(method, url, body, timeout, options)
		end
		if result == nil and isTokenRefusal(status, errorBody) then
			err = SearchIndexAPI.tokenRefusedMessage()
			log:error(err)
		end
	end
	return result, err, status, errorBody
end

--- A path the backend returned (such as a chat page), as a full URL.
function SearchIndexAPI.pageUrl(path)
	return SearchIndexAPI._getBaseUrl() .. path
end

return SearchIndexAPI
