-- lrgenius-server API Wrapper
-- Provides functions to interact with the lrgenius-server backend (Rust).

SearchIndexAPI = {}

local function getBaseUrl()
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
	return getBaseUrl() .. "/mcp"
end

function SearchIndexAPI.isLocalBackend()
	local url = getBaseUrl()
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
-- has its file there; the user pastes its token into the Backend Server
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
local function withAuthHeader(headers)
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
	local paste = "paste what it prints under Plug-in Manager → LrGeniusAI → Backend Server → Access token."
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
		.. getBaseUrl()
		.. " wants its access token. On the computer it runs on, run `geniusai-server token` "
		.. "(in Docker: `docker exec geniusai-server /app/geniusai-server token`) and "
		.. paste
end

-- Whether the names Lightroom's face recognition put on a photo may be sent
-- with this request.
--
-- A caller that asked the user -- the Analyze & Index dialog has the checkbox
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
local function appendLocalEngineChunks(mimeChunks)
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
	LOGS = "/v1/server/logs",
	LOGS_RAW = "/v1/server/logs", -- suffix /<log_type>/raw
	INITIALIZE = "/v1/db/bind",

	-- Database
	STATS = "/v1/db/stats",
	DB_BACKUP = "/v1/db/backups",

	-- Stored photo records
	GET_PHOTO_DATA = "/v1/photos/lookup",
	GET_IDS = "/v1/photos/ids",
	REMOVE = "/v1/photos/remove",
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
	KEYWORDS_CLUSTER = "/v1/keywords/clusters",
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

--- The two generation settings for a request: the caller's value, else the
--- saved setting, else the default. Each provider uses only one of them (see
--- AiProviders.appliesTemperature); both are always sent and the backend
--- picks, so a request never depends on the plug-in knowing every model.
local function temperatureFor(options)
	return tostring(options.temperature or (prefs and prefs.temperature) or Defaults.defaultTemperature)
end

local function reasoningEffortFor(options)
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
local function appendLocationChunks(mimeChunks, options)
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

-- Forward declarations for private helper functions
local _request
local _requestMultipart
local _urlEncode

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
	local url = getBaseUrl() .. path
	for _, segment in ipairs({ ... }) do
		url = url .. "/" .. _urlEncode(tostring(segment))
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

-- Catalog DB migrations: one-time backend operations per catalog (e.g. claim_photos after cross-catalog soft state).
-- Each entry: { id = "unique_id", run = function(progressScope) return ok, err [, userMessage] end }. progressScope is optional (nil for migrations that don't need it). Optional userMessage is shown via LrDialogs when present.
local CATALOG_DB_MIGRATIONS = {
	{
		id = "claim_photos_v1",
		run = function(progressScope)
			local ok, err, result = SearchIndexAPI.claimPhotosForCatalog(progressScope)
			local msg = (ok and result and (result.claimed or 0) >= 0)
					and (LOC(
						"$$$/LrGeniusAI/SearchIndexAPI/PhotosClaimedCount=^1 photos claimed for this catalog.",
						tostring(result.claimed or 0)
					))
				or nil
			return ok, err, msg
		end,
	},
	-- Add future migrations here, e.g. { id = "some_breaking_change_v1", run = function(progressScope) ... return ok, err [, userMessage] end },
}

local MIGRATION_IN_PROGRESS_PREFIX = "in_progress"
-- A live migration task re-writes its marker every MIGRATION_HEARTBEAT_INTERVAL_SECONDS seconds.
-- Anything older than STALE_IN_PROGRESS_SECONDS is assumed orphaned (crashed/killed task).
-- Keep the stale threshold several multiples of the heartbeat so a brief scheduler hiccup
-- doesn't cause a parallel migration to start.
local MIGRATION_HEARTBEAT_INTERVAL_SECONDS = 30
local STALE_IN_PROGRESS_SECONDS = 120
-- LrC caches this module per plugin-session; any `in_progress` marker whose timestamp predates
-- SESSION_START_TIME was written by a prior process and its owning task no longer exists.
local SESSION_START_TIME = LrDate.currentTime()
-- In-session guard: short-circuits re-entry within the same plugin session, regardless of
-- what's persisted in the plugin property. Survives nothing; exists only to defend against
-- logic bugs where the property check doesn't fire fast enough.
local _migrationTaskRunning = false

local function formatInProgressMarker()
	return MIGRATION_IN_PROGRESS_PREFIX .. ":" .. tostring(math.floor(LrDate.currentTime()))
end

-- Rewrites the in_progress:<ts> marker with a current timestamp so the stale-detection check
-- doesn't evict a long-running live migration. No-op if the marker is no longer present
-- (e.g., the migration task just finished and stripped it).
local function updateInProgressHeartbeat(catalog)
	local ok, err = Util.privateCatalogWrite(catalog, function()
		local cur = catalog:getPropertyForPlugin(_PLUGIN, "catalogDbMigrations") or ""
		local fresh = formatInProgressMarker()
		local updated, n = cur:gsub(MIGRATION_IN_PROGRESS_PREFIX .. ":%d+", fresh, 1)
		if n > 0 and updated ~= cur then
			catalog:setPropertyForPlugin(_PLUGIN, "catalogDbMigrations", updated)
		end
	end)
	if not ok then
		error(err)
	end
end

-- Rewrites the catalogDbMigrations property. Logged, not raised: every caller
-- is on a path that must go on (or end cleanly) when the catalog is busy.
-- @return boolean written
local function writeMigrationState(catalog, change, what)
	local ok, err = Util.privateCatalogWrite(catalog, function()
		local current = catalog:getPropertyForPlugin(_PLUGIN, "catalogDbMigrations") or ""
		catalog:setPropertyForPlugin(_PLUGIN, "catalogDbMigrations", change(current))
	end)
	if not ok then
		log:error("Could not " .. what .. ": " .. tostring(err))
	end
	return ok
end

local function shouldUseGlobalPhotoId()
	return prefs and prefs.useGlobalPhotoId ~= false
end

local function parseCompletedMigrations(raw)
	local completed = {}
	local inProgress = false
	local inProgressSince = nil
	if raw and raw ~= "" then
		-- Trimmed into a fresh local rather than reassigning the loop
		-- variable: Lightroom's Lua 5.1 allows that, but 5.3+ makes the
		-- generic-for control variable const, and the headless `busted` suite
		-- runs on the system Lua — where the whole module failed to load.
		for rawPart in string.gmatch(raw, "([^,]+)") do
			local part = rawPart:match("^%s*(.-)%s*$") or rawPart
			if part == MIGRATION_IN_PROGRESS_PREFIX then
				-- Legacy unversioned marker (pre-timestamp plugin version): treat as stale.
				inProgress = true
				inProgressSince = inProgressSince or 0
			else
				local ts = part:match("^" .. MIGRATION_IN_PROGRESS_PREFIX .. ":(%d+)$")
				if ts then
					inProgress = true
					inProgressSince = tonumber(ts) or 0
				else
					completed[part] = true
				end
			end
		end
	end
	return completed, inProgress, inProgressSince
end

local function isInProgressStale(inProgressSince)
	if not inProgressSince then
		return false
	end
	-- 0 is reserved for legacy unversioned markers — always stale.
	if inProgressSince == 0 then
		return true
	end
	if inProgressSince < SESSION_START_TIME then
		return true
	end
	if (LrDate.currentTime() - inProgressSince) > STALE_IN_PROGRESS_SECONDS then
		return true
	end
	return false
end

local function stripInProgressMarkers(raw)
	if not raw or raw == "" then
		return ""
	end
	local cleaned = raw:gsub(MIGRATION_IN_PROGRESS_PREFIX .. ":%d+", "")
		:gsub(MIGRATION_IN_PROGRESS_PREFIX, "")
		:gsub(",+", ",")
		:gsub("^,", "")
		:gsub(",$", "")
		:gsub("^%s*(.-)%s*$", "%1")
	return cleaned
end

--- Ensures all registered catalog DB migrations have been run for the active catalog. Runs pending ones in background; uses catalog plugin property catalogDbMigrations so each migration runs once per catalog.
local function ensureDbMigrationsDone()
	local catalog = LrApplication.activeCatalog()
	if not catalog then
		return
	end
	if _migrationTaskRunning then
		return
	end
	local raw = catalog:getPropertyForPlugin(_PLUGIN, "catalogDbMigrations") or ""
	local completed, inProgress, inProgressSince = parseCompletedMigrations(raw)

	-- Recover from crashed/killed prior migrations that left the marker poisoned.
	if inProgress and isInProgressStale(inProgressSince) then
		local age = inProgressSince and (LrDate.currentTime() - inProgressSince) or -1
		log:warn(
			"Clearing stale catalogDbMigrations in_progress marker (age="
				.. tostring(math.floor(age))
				.. "s, pre_session="
				.. tostring(inProgressSince and inProgressSince < SESSION_START_TIME)
				.. ")"
		)
		if not writeMigrationState(catalog, stripInProgressMarkers, "clear the stale migration marker") then
			return
		end
		raw = catalog:getPropertyForPlugin(_PLUGIN, "catalogDbMigrations") or ""
		completed, inProgress = parseCompletedMigrations(raw)
	end

	if inProgress then
		return
	end
	local pending = {}
	for _, m in ipairs(CATALOG_DB_MIGRATIONS) do
		if not completed[m.id] then
			pending[#pending + 1] = m
		end
	end
	if #pending == 0 then
		return
	end
	-- Not started when the marker cannot be written: a migration nobody can
	-- see running would be started a second time by the next caller.
	local marked = writeMigrationState(catalog, function(current)
		local marker = formatInProgressMarker()
		return (current == "" or current:match("%S") == nil) and marker or (current .. "," .. marker)
	end, "mark the catalog migrations as running")
	if not marked then
		return
	end
	_migrationTaskRunning = true
	local heartbeatStop = false

	-- Heartbeat task: periodically refreshes the in_progress:<ts> timestamp so a long-running
	-- migration isn't mistaken for a crashed one. Sleeps in 1-second chunks so it can exit
	-- quickly once the main task finishes (avoids a race where it re-writes the marker after
	-- cleanup has already stripped it). A failed write is logged and the loop goes on: a
	-- heartbeat that died on its first busy catalog let a live migration look stale (#506).
	LrTasks.startAsyncTask(function()
		while not heartbeatStop do
			for _ = 1, MIGRATION_HEARTBEAT_INTERVAL_SECONDS do
				if heartbeatStop then
					return
				end
				LrTasks.sleep(1)
			end
			if heartbeatStop then
				return
			end
			local beatOk, beatErr = LrTasks.pcall(updateInProgressHeartbeat, catalog)
			if not beatOk then
				log:warn("Catalog DB migration heartbeat could not be written: " .. tostring(beatErr))
			end
		end
	end)

	LrTasks.startAsyncTask(function()
		local runOk, runErr = LrTasks.pcall(function()
			for _, m in ipairs(pending) do
				local progressScope
				if m.id == "claim_photos_v1" then
					progressScope = LrProgressScope({
						title = LOC("$$$/LrGeniusAI/SearchIndexAPI/claimingPhotos=Claiming photos for this catalog..."),
						functionContext = nil,
					})
				end
				local ok, err, userMessage
				if type(m.run) == "function" then
					local status, a, b, c = LrTasks.pcall(function()
						return m.run(progressScope)
					end)
					if status then
						ok, err, userMessage = a, b, c
					else
						ok, err, userMessage = false, tostring(a), nil
					end
				end
				if ok then
					-- Appended to what is there, marker included: the marker stays
					-- until every pending migration has run (stripped below).
					writeMigrationState(catalog, function(current)
						return (current == "" or current:match("%S") == nil) and m.id or (current .. "," .. m.id)
					end, "record the completed migration " .. tostring(m.id))
					log:info("Catalog DB migration completed: " .. tostring(m.id))
					if userMessage and userMessage ~= "" then
						LrDialogs.message(
							LOC("$$$/LrGeniusAI/PluginInfo/ClaimPhotosTitle=Claim photos"),
							userMessage,
							"info"
						)
					end
				else
					log:warn("Catalog DB migration failed: " .. tostring(m.id) .. " - " .. tostring(err))
					if m.id == "claim_photos_v1" then
						LrDialogs.message(
							LOC("$$$/LrGeniusAI/PluginInfo/ClaimPhotosFailed=Claim photos failed"),
							tostring(err or LOC("$$$/LrGeniusAI/common/UnknownError=Unknown error"))
								.. "\n\n"
								.. LOC(
									"$$$/LrGeniusAI/SearchIndexAPI/ClaimPhotosRetryHint=You can try again from Plug-in Manager → LrGeniusAI → Backend Server → Claim photos for this catalog."
								),
							"critical"
						)
					end
				end
				if progressScope then
					progressScope:done()
				end
			end
		end)
		-- Every exit path ends here, a crashed migration included: a marker left
		-- behind blocks every waiter until it goes stale (#506). The heartbeat is
		-- stopped first so it cannot write the marker back. Should this write
		-- fail too, the marker goes stale after STALE_IN_PROGRESS_SECONDS and the
		-- next caller clears it.
		heartbeatStop = true
		writeMigrationState(catalog, stripInProgressMarkers, "clear the migration marker")
		_migrationTaskRunning = false
		if not runOk then
			log:error("Catalog DB migration task crashed: " .. tostring(runErr))
		end
	end)
end

local function allCatalogDbMigrationsCompleted(completed)
	for _, m in ipairs(CATALOG_DB_MIGRATIONS) do
		if not completed[m.id] then
			return false
		end
	end
	return true
end

--- Whether the active catalog still has a one-time migration (the photo claim)
--- to run or running. Reads the marker only: starts nothing and waits for nothing.
--- @return boolean
function SearchIndexAPI.catalogMigrationsPending()
	local catalog = LrApplication.activeCatalog()
	if not catalog then
		return false
	end
	local completed = parseCompletedMigrations(catalog:getPropertyForPlugin(_PLUGIN, "catalogDbMigrations") or "")
	return not allCatalogDbMigrationsCompleted(completed)
end

--- Waits for catalog-scoped DB migrations (tracked by `catalogDbMigrations`) to complete.
--- This is important because backend operations (e.g. photo claiming visibility) can race if we start
--- indexing before `claim_photos_v1` finishes.
--- @param timeoutSeconds number
--- @return boolean success (all migrations completed)
local function waitForCatalogDbMigrationsDone(timeoutSeconds)
	local catalog = LrApplication.activeCatalog()
	if not catalog then
		return false
	end

	timeoutSeconds = tonumber(timeoutSeconds) or 600
	local start = LrDate.currentTime()
	local sawInProgress = false

	while (LrDate.currentTime() - start) < timeoutSeconds do
		local raw = catalog:getPropertyForPlugin(_PLUGIN, "catalogDbMigrations") or ""
		local completed, inProgress, inProgressSince = parseCompletedMigrations(raw)

		if allCatalogDbMigrationsCompleted(completed) then
			return true
		end

		if inProgress then
			-- A stale marker means no task is actually running — don't block waiting for a ghost.
			if isInProgressStale(inProgressSince) then
				log:warn("waitForCatalogDbMigrationsDone: stale in_progress marker detected, aborting wait")
				return false
			end
			sawInProgress = true
		elseif sawInProgress then
			-- Previously observed in_progress, now gone but not all completed → migration failed.
			return false
		end

		LrTasks.sleep(0.5)
	end

	return false
end

--- Returns the stable catalog identifier for the active catalog (for backend catalog-scoped operations).
--- Raises when there is none: most callers send `catalog_id` only when they
--- have one, and a request without it would index photos that belong to no
--- catalog. The task that needed the ID reports the error instead (the first
--- request of a new catalog, while Lightroom kept the catalog busy).
local function getCatalogIdValue()
	local id, err = Util.getCatalogIdentifier()
	if not id then
		log:error("getCatalogId: " .. tostring(err))
		error(
			"LrGeniusAI could not identify this catalog ("
				.. tostring(err)
				.. "). Try again when Lightroom has finished writing to the catalog."
		)
	end
	return id
end

local function getCatalogId()
	local id = getCatalogIdValue()
	if not id then
		return nil
	end
	ensureDbMigrationsDone()
	-- Block until the background catalog DB migrations (including photo claiming) finish.
	-- Prevents backend requests from failing when the catalog hasn't been fully "claimed" yet.
	local ok = waitForCatalogDbMigrationsDone(tonumber(prefs and prefs.dbMigrationWaitTimeoutSeconds) or 600)
	if not ok then
		log:warn("getCatalogId: timed out or failed waiting for catalogDbMigrations to complete")
	end
	return id
end

local function getPhotoIdForPhoto(photo)
	if not photo then
		return nil, "Photo is nil"
	end
	if shouldUseGlobalPhotoId() then
		return Util.getGlobalPhotoIdForPhoto(photo, {
			windowBytes = Util.getDefaultPartialHashWindowBytes(),
		})
	end
	local uuid = photo:getRawMetadata("uuid")
	if not uuid or uuid == "" then
		return nil, "Photo UUID is missing"
	end
	return uuid, nil
end

function SearchIndexAPI.getPhotoIdForPhoto(photo)
	return getPhotoIdForPhoto(photo)
end

--- The backend IDs of many photos at once. Use this, not getPhotoIdForPhoto
--- in a loop, wherever a whole catalog or a large selection is resolved:
--- newly computed identities are then saved a chunk per catalog write gate,
--- not one gate per photo (#506).
--- @param photos table LrPhoto list
--- @param options table|nil { isCanceled = function, onProgress = function(done, total) }
--- @return table|nil IDs in the order of `photos`
--- @return string|nil error ("canceled" when canceled)
local function getPhotoIdsForPhotos(photos, options)
	options = options or {}
	if shouldUseGlobalPhotoId() then
		return Util.getGlobalPhotoIdsForPhotos(photos, {
			windowBytes = Util.getDefaultPartialHashWindowBytes(),
			isCanceled = options.isCanceled,
			onProgress = options.onProgress,
		})
	end
	local ids = {}
	if #photos == 0 then
		return ids, nil
	end
	local uuids = LrApplication.activeCatalog():batchGetRawMetadata(photos, { "uuid" })
	for index, photo in ipairs(photos) do
		local uuid = uuids[photo] and uuids[photo].uuid
		if Util.nilOrEmpty(uuid) then
			return nil, "Photo UUID is missing"
		end
		ids[index] = uuid
	end
	return ids, nil
end

SearchIndexAPI.getPhotoIdsForPhotos = getPhotoIdsForPhotos

function SearchIndexAPI.findPhotoByPhotoId(photoId)
	if not photoId or photoId == "" then
		return nil
	end

	return SearchIndexAPI.findPhotosByPhotoIds({ photoId })[1]
end

function SearchIndexAPI.findPhotosByPhotoIds(photoIds)
	local photos = {}
	if type(photoIds) ~= "table" or #photoIds == 0 then
		return photos
	end

	local catalog = LrApplication.activeCatalog()
	if not shouldUseGlobalPhotoId() then
		for _, photoId in ipairs(photoIds) do
			local photo = catalog:findPhotoByUuid(photoId)
			if photo then
				table.insert(photos, photo)
			else
				log:warn(
					"findPhotosByPhotoIds: Photo with UUID "
						.. tostring(photoId)
						.. " not found in catalog (non-global IDs)."
				)
			end
		end
		return photos
	end

	local idSet = {}
	local remaining = 0
	for _, photoId in ipairs(photoIds) do
		if not idSet[photoId] then
			idSet[photoId] = true
			remaining = remaining + 1
		end
	end

	local photoById = {}
	local identityErrors = {}
	local startedAt = LrDate.currentTime()
	local allPhotos = catalog:getAllPhotos()
	local allPhotosElapsed = math.floor((LrDate.currentTime() - startedAt) * 1000)
	log:trace(
		"findPhotosByPhotoIds: catalog:getAllPhotos() returned "
			.. tostring(#allPhotos)
			.. " photos in "
			.. tostring(allPhotosElapsed)
			.. "ms"
	)

	for _, photo in ipairs(allPhotos) do
		-- Resolve through the same catalog cache used for indexing and claims;
		-- new photos no longer have a globalPhotoId property on the photo.
		local candidateId, idErr = getPhotoIdForPhoto(photo)
		if not candidateId then
			identityErrors[#identityErrors + 1] = tostring(idErr)
		end
		if candidateId and idSet[candidateId] and not photoById[candidateId] then
			photoById[candidateId] = photo
			remaining = remaining - 1
			if remaining == 0 then
				break
			end
		end
	end

	if #identityErrors > 0 then
		ErrorHandler.handleError("Could not resolve photo identities", SearchIndexAPI.condenseMessages(identityErrors))
	end

	for _, photoId in ipairs(photoIds) do
		local photo = photoById[photoId]
		if photo then
			table.insert(photos, photo)
		else
			log:warn("findPhotosByPhotoIds: Photo with global ID " .. tostring(photoId) .. " not found in catalog.")
		end
	end

	return photos
end

---
-- Exports a photo to a temporary location for processing.
-- @param photo The Lightroom photo object to export.
-- @return string|nil The path to the exported JPEG file, or nil on failure.
--
function SearchIndexAPI.exportPhotoForIndexing(photo)
	if photo == nil then
		log:error("exportPhotoForIndexing: photo is nil. Probably it got deleted in the meantime.")
		return nil
	end

	local photoName = LrPathUtils.leafName(photo:getFormattedMetadata("fileName"))

	local exportSession = LrExportSession({
		photosToExport = { photo },
		exportSettings = exportSettingsFor(),
	})

	local resultPath = nil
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
			log:error("Failed to export photo for indexing. " .. (path or "unknown error"))
			resultPath = nil
		end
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
		catalog_id = getCatalogId(),
		tasks = options.tasks or {},
		provider = options.provider,
		model = options.model,
		api_key = options.api_key,
		language = options.language or (prefs and prefs.generateLanguage) or "English",
		temperature = temperatureFor(options),
		reasoning_effort = reasoningEffortFor(options),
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
		-- Local-engine tuning. Ignored by every remote provider; changing one
		-- makes the server reload the local model, so these are settings the
		-- user adjusts in Plug-in Manager, not per photo.
		llm_n_ctx = engine.llm_n_ctx,
		llm_n_parallel = engine.llm_n_parallel,
		llm_gpu_layers = engine.llm_gpu_layers,
	}

	log:trace("Analyzing and indexing photo (by reference): " .. tostring(filePath) .. " id " .. photoId)

	local response, err = _request("POST", url, body, 720)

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
			location_sublocation = po.location_sublocation,
			location_city = po.location_city,
			location_state = po.location_state,
			location_country = po.location_country,
			location_country_code = po.location_country_code,
			gps_latitude = po.gps_latitude,
			gps_longitude = po.gps_longitude,
		})
	end

	-- Everything not per-photo comes from the first entry: those fields are
	-- run-constant, which is exactly why the server can pin them in its cache.
	local base = entries[1].options or options
	local engine = SearchIndexAPI.localEngineFields()
	local body = {
		images = images,
		catalog_id = getCatalogId(),
		tasks = options.tasks or {},
		provider = options.provider,
		model = options.model,
		api_key = options.api_key,
		language = options.language or (prefs and prefs.generateLanguage) or "English",
		temperature = temperatureFor(options),
		reasoning_effort = reasoningEffortFor(options),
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
		submit_keywords = tostring(options.submit_keywords or false),
		submit_face_tags = tostring(SearchIndexAPI.wantsFaceNames(options)),
		submit_folder_names = tostring(options.submit_folder_names or false),
		user_context = base.user_context or options.user_context,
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
	local response, err = _request("POST", SearchIndexAPI.url("INDEX_BY_REFERENCE"), body, timeout)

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
	local cid = getCatalogId()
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
	table.insert(mimeChunks, { name = "temperature", value = temperatureFor(options) })
	table.insert(mimeChunks, { name = "reasoning_effort", value = reasoningEffortFor(options) })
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
	appendLocationChunks(mimeChunks, options)
	if options.server_url then
		table.insert(mimeChunks, { name = "server_url", value = options.server_url })
	end
	appendLocalEngineChunks(mimeChunks)

	table.insert(mimeChunks, {
		name = "image",
		fileName = filename,
		filePath = filepath,
		contentType = "image/jpeg",
	})

	log:trace("Generating AI edit recipe for photo: " .. filename .. " with id " .. photoId)
	local response, err = _requestMultipart(url, mimeChunks, 720)
	return SearchIndexAPI.interpretEditResponse(response, err)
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
	local cid = getCatalogId()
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
	table.insert(mimeChunks, { name = "temperature", value = temperatureFor(options) })
	table.insert(mimeChunks, { name = "reasoning_effort", value = reasoningEffortFor(options) })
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
	appendLocationChunks(mimeChunks, options)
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

	-- Regeneration control: if false, server will only fill missing fields
	table.insert(mimeChunks, { name = "regenerate_metadata", value = tostring(options.regenerate_metadata ~= false) })
	appendLocalEngineChunks(mimeChunks)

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

	local response, err = _requestMultipart(url, mimeChunks, 720)

	return SearchIndexAPI.interpretIndexResponse(response, err, filename)
end

---
-- Builds a URL with optional query parameters.
--
local function buildUrlWithParams(baseUrl, params)
	local queryParts = {}
	for key, value in pairs(params) do
		if value ~= nil then
			table.insert(queryParts, key .. "=" .. tostring(value))
		end
	end

	if #queryParts > 0 then
		return baseUrl .. "?" .. table.concat(queryParts, "&")
	else
		return baseUrl
	end
end

-- `quality_sort` used to be the second parameter. `/search` never read it —
-- it was the wire half of a "prettiest / ugliest" feature that had no UI
-- either — so it is gone rather than left as a field the backend ignores.
function SearchIndexAPI.searchIndex(searchTerm, photosToSearch, searchOptions)
	local hasTerm = type(searchTerm) == "string" and searchTerm ~= ""
	local params = {
		-- Optional: without one the backend answers "the best N" by aesthetic score.
		term = hasTerm and searchTerm or nil,
	}
	local cid = getCatalogId()
	if cid then
		params.catalog_id = cid
	end

	local url = SearchIndexAPI.url("SEARCH")

	-- Build search_sources for API (snake_case). If searchOptions is nil, backend uses defaults.
	local search_sources = nil
	local relevance_strictness = nil
	local max_results = nil
	-- Ranking: `sort`, `minAesthetic`, `genres`, `aestheticWeight` (see
	-- Util.searchRankingOptions). Absent keys are simply not sent.
	local ranking = nil
	if searchOptions then
		search_sources = {
			semantic_siglip = searchOptions.semanticSiglip ~= false,
			metadata = searchOptions.metadata ~= false,
			metadata_fields = searchOptions.metadataFields or { "flattened_keywords", "alt_text", "caption", "title" },
		}
		relevance_strictness = searchOptions.relevanceStrictness
		max_results = searchOptions.maxResults
		if
			searchOptions.sort
			or searchOptions.minAesthetic
			or searchOptions.genres
			or searchOptions.aestheticWeight
		then
			ranking = {
				sort = searchOptions.sort,
				min_aesthetic = searchOptions.minAesthetic,
				genres = searchOptions.genres,
				aesthetic_weight = searchOptions.aestheticWeight,
			}
		end
	end

	local function addTuning(body)
		if search_sources then
			body.search_sources = search_sources
		end
		if relevance_strictness ~= nil then
			body.relevance_strictness = relevance_strictness
		end
		if max_results ~= nil then
			body.max_results = max_results
		end
		if ranking then
			for key, value in pairs(ranking) do
				body[key] = value
			end
		end
		return body
	end

	if photosToSearch and #photosToSearch > 0 then
		-- Perform a scoped search via POST
		local photoIds, idErr = getPhotoIdsForPhotos(photosToSearch)
		if not photoIds then
			return nil, "Could not resolve photo identity for search: " .. tostring(idErr)
		end

		local body = addTuning({
			term = hasTerm and searchTerm or nil,
			photo_ids = photoIds,
			catalog_id = getCatalogId(),
		})
		local postUrl = buildUrlWithParams(url, params)

		log:trace("Searching index via POST (scoped): " .. postUrl)
		return _request("POST", postUrl, body)
	else
		-- Global search: use POST when search_sources or tuning params are provided so we can send JSON body
		if search_sources or relevance_strictness ~= nil or max_results ~= nil or ranking or not hasTerm then
			local body = addTuning({ term = hasTerm and searchTerm or nil, catalog_id = getCatalogId() })
			local postUrl = buildUrlWithParams(url, params)
			log:trace("Searching index via POST (global with options): " .. postUrl)
			return _request("POST", postUrl, body)
		end
		local getUrl = buildUrlWithParams(url, params)
		log:trace("Searching index via GET (global): " .. getUrl)
		return _request("GET", getUrl)
	end
end

---
-- The genres a search can be restricted to, from the classifier's own list.
--
-- @return table|nil `{ { id = "macro", label = "Macro" }, ... }` — `other` last — or nil
--   when the backend is older than the endpoint or unreachable (the dialog then
--   offers no genre filter rather than a made-up one).
-- @return string|nil The error, when there is one.
--
function SearchIndexAPI.getSearchGenres()
	local result, err = _request("GET", SearchIndexAPI.url("SEARCH_GENRES"))
	if err then
		log:warn("Could not read the genre list: " .. tostring(err))
		return nil, err
	end
	if type(result) ~= "table" or type(result.genres) ~= "table" then
		return nil, "unexpected answer"
	end
	return result.genres
end

function SearchIndexAPI.getStats()
	local cid = getCatalogId()
	local url = SearchIndexAPI.url("STATS")
	if cid then
		url = url .. (url:find("?") and "&" or "?") .. "catalog_id=" .. cid
	end
	return _request("GET", url)
end

function SearchIndexAPI.getBackendVersion()
	return _request("GET", SearchIndexAPI.url("VERSION"))
end

function SearchIndexAPI.checkVersionCompatibility()
	local pluginVersion = tostring(Info.MAJOR) .. "." .. tostring(Info.MINOR) .. "." .. tostring(Info.REVISION)
	local pluginReleaseTag = "v" .. pluginVersion
	local body = {
		plugin_version = pluginVersion,
		plugin_release_tag = pluginReleaseTag,
		plugin_build = tonumber(Info.BUILD) or 0,
	}
	return _request("POST", SearchIndexAPI.url("VERSION_CHECK"), body)
end

function SearchIndexAPI.ensureVersionCompatibility()
	local result, err = SearchIndexAPI.checkVersionCompatibility()
	if err then
		return false, "Version check request failed: " .. tostring(err), nil
	end
	if type(result) ~= "table" then
		return false, "Version check failed: invalid response from backend.", nil
	end
	if result.compatible then
		return true, nil, result
	end

	local pluginTag = tostring(result.plugin_release_tag or ("v" .. tostring(result.plugin_version or "unknown")))
	local backendTag = tostring(result.backend_release_tag or ("v" .. tostring(result.backend_version or "unknown")))
	local reason = tostring(result.reason or "plugin and backend version differ")
	local message = "Plugin and backend versions are not compatible.\n"
		.. "Plugin: "
		.. pluginTag
		.. "\n"
		.. "Backend: "
		.. backendTag
		.. "\n"
		.. "Reason: "
		.. reason
	return false, message, result
end

function SearchIndexAPI.formatStats(stats)
	if type(stats) ~= "table" then
		return "No statistics available."
	end

	local photos = stats.photos or {}
	local faces = stats.faces or {}
	local persons = stats.persons or {}

	return table.concat({
		"Photos total: " .. tostring(photos.total or 0),
		"Photos with embeddings: " .. tostring(photos.with_embedding or 0),
		"Photos with title: " .. tostring(photos.with_title or 0),
		"Photos with caption: " .. tostring(photos.with_caption or 0),
		"Photos with keywords: " .. tostring(photos.with_keywords or 0),
		"Faces total: " .. tostring(faces.total or 0),
		"Persons total: " .. tostring(persons.total or 0),
	}, "\n")
end

function SearchIndexAPI.getAllIndexedPhotoIds(requireEmbeddings)
	local url = SearchIndexAPI.url("GET_IDS")
	local params = {}
	if requireEmbeddings then
		params.has_embedding = "true"
	end
	local cid = getCatalogId()
	if cid then
		params.catalog_id = cid
	end
	if next(params) then
		local sep = "?"
		for k, v in pairs(params) do
			url = url .. sep .. k .. "=" .. v
			sep = "&"
		end
	end
	return _request("GET", url)
end

function SearchIndexAPI.getAllIndexedPhotoUUIDs(requireEmbeddings)
	return SearchIndexAPI.getAllIndexedPhotoIds(requireEmbeddings)
end

---
-- Retrieves stored metadata for a photo by ID.
-- @param photoId The photo ID to retrieve.
-- @return table|nil Response containing metadata and quality fields, or nil on error.
-- Response structure:
--   {
--     status = "success",
--     photo_id = "...",
--     metadata = { title = "...", caption = "...", keywords = {...}, alt_text = "..." },
--   }
--
function SearchIndexAPI.getPhotoData(photoId)
	if not photoId then
		log:error("getPhotoData: photo_id is required")
		return nil
	end

	local url = SearchIndexAPI.url("GET_PHOTO_DATA")
	local body = { photo_id = photoId }
	local cid = getCatalogId()
	if cid then
		body.catalog_id = cid
	end

	log:trace("Retrieving photo data for photo_id: " .. photoId)

	local result, err = _request("POST", url, body)
	-- The transport failure is returned, not just logged: "the backend is
	-- unreachable" and "this photo was never indexed" both arrive here as a
	-- nil record, and a caller that cannot tell them apart reports a dead
	-- server as several thousand photos quietly having no data.
	if err then
		log:error("Failed to retrieve photo data: " .. err)
		return nil, err
	end

	if result and result.status == "success" then
		log:trace("Successfully retrieved photo data for photo_id: " .. photoId)
		return result
	else
		log:warn("Photo data not found for photo_id: " .. photoId)
		return nil
	end
end

function SearchIndexAPI.groupSimilarPhotos(photoIds, options)
	options = options or {}
	if type(photoIds) ~= "table" or #photoIds == 0 then
		return nil, "photo_ids required"
	end

	local body = {
		photo_ids = photoIds,
		phash_threshold = options.phash_threshold or "auto",
		clip_threshold = options.clip_threshold or "auto",
		time_delta_seconds = options.time_delta_seconds or 2,
		culling_preset = options.culling_preset or "default",
	}

	local result, err = _request("POST", SearchIndexAPI.url("GROUP_SIMILAR"), body, 300)
	if err then
		log:error("groupSimilarPhotos failed: " .. tostring(err))
		return nil, err
	end
	return result
end

---
-- Groups and ranks photos for culling.
--
-- Each returned group carries `keep_all` (boolean) and `intentional_set`
-- ("bracket" | "focus_stack" | "panorama" | null). A keep-all group is an
-- exposure bracket, focus stack or panorama — one picture spread across several
-- frames — and the backend guarantees its `reject_candidate_photo_ids` is
-- empty. Branch on `keep_all`, not on `group_type`: the type field gained new
-- values and an older client would treat an unfamiliar one as an ordinary
-- group.
--
-- `summary` additionally reports `intentional_set_group_count` and
-- `intentional_set_photo_count`.
--
-- `warning` is every caveat for the run in one string, or nil: photos never
-- analyzed, no embeddings, or an AI quality score that could not be computed.
-- Show it as is. `warnings` holds the same caveats as a list.
--
-- Each photo's `metrics` may carry `semantic` plus `semantic_axis`
-- ("action" | "expression" | "candid") — a zero-shot score for what the genre
-- is actually judged on, which the technical signals cannot express. Absent
-- when the photo has no embedding (the fast cull ingest skips it) or the preset
-- names no axis.
--
-- @param photoIds table Array of stable photo IDs.
-- @param options table phash_threshold, clip_threshold, time_delta_seconds,
--   culling_preset, use_iqa (defaults true; scores the aesthetic term with
--   CLIP-IQA over stored embeddings), semantic_weight (overrides the preset's
--   weight for the genre axis; 0 disables it), include_stored_metadata
--   (echoes each photo's stored cull_* inputs under photos[].stored_metadata,
--   for building evaluation fixtures) and include_embeddings (echoes each
--   photo's embedding, packed, as photos[].embedding_q8, so a fixture groups
--   the way the backend did when it is replayed).
-- @return table|nil result, string|nil error
---
function SearchIndexAPI.cullPhotos(photoIds, options)
	options = options or {}
	if type(photoIds) ~= "table" or #photoIds == 0 then
		return nil, "photo_ids required"
	end

	local body = {
		photo_ids = photoIds,
		phash_threshold = options.phash_threshold or "auto",
		clip_threshold = options.clip_threshold or "auto",
		culling_preset = options.culling_preset or "default",
	}
	-- "auto" leaves the field out, and the backend then uses the preset's own
	-- burst window (1s default, 2s event, 3s sports). Sending the string would
	-- be a 400. Anything else goes through as before, 2 when unset.
	if options.time_delta_seconds ~= "auto" then
		body.time_delta_seconds = options.time_delta_seconds or 2
	end
	if options.include_stored_metadata then
		body.include_stored_metadata = true
	end
	if options.include_embeddings then
		body.include_embeddings = true
	end
	-- Judge each burst by its key people's faces (named in People, or in many
	-- of the photos). Needs the faces task in the prep pass.
	if options.key_people then
		body.key_people = true
	end
	-- Reorder each burst by the photographer's learned culling style.
	if options.use_taste then
		body.use_taste = true
	end
	-- Choose across the whole selection instead of a pick per burst: a number
	-- of photos or a share of them, and highlights among them.
	if type(options.target_count) == "number" then
		body.target_count = options.target_count
	elseif type(options.target_fraction) == "number" then
		body.target_fraction = options.target_fraction
	end
	if type(options.highlights_count) == "number" and options.highlights_count > 0 then
		body.highlights_count = options.highlights_count
	end
	-- Overrides the preset's own weight for the genre semantic axis (peak
	-- action, expression, candid moment). Exposed so the signal can be swept
	-- from outside without a backend rebuild; nil leaves the preset in charge.
	if type(options.semantic_weight) == "number" then
		body.semantic_weight = options.semantic_weight
	end
	-- How hard to cull: scales the preset's reject margin (see
	-- `Util.cullRejectMarginScale`). nil keeps the preset's own margin.
	if type(options.reject_margin_scale) == "number" then
		body.reject_margin_scale = options.reject_margin_scale
	end

	local result, err = _request("POST", SearchIndexAPI.url("CULL"), body, 300)
	if err then
		log:error("cullPhotos failed: " .. tostring(err))
		return nil, err
	end
	return result
end

---
-- Ask the backend which of the given photo IDs still lack data for `tasks`.
--
-- `SearchIndexAPI.getMissingPhotosFromIndex` answers the same question but
-- always walks the entire catalog first, which is far too heavy for a
-- pre-flight over a selection. This checks exactly the IDs it is handed.
-- @param photoIds table Array of photo IDs to test.
-- @param tasks table Array of task names, e.g. { "cull" }.
-- @return table|nil Array of photo IDs needing work, or nil plus an error.
function SearchIndexAPI.checkUnprocessedPhotoIds(photoIds, tasks)
	if type(photoIds) ~= "table" or #photoIds == 0 then
		return {}, nil
	end

	local body = {
		photo_ids = photoIds,
		tasks = tasks or { "cull" },
		regenerate_metadata = false,
	}

	local result, err = _request("POST", SearchIndexAPI.url("CHECK_UNPROCESSED"), body, 120)
	if err then
		log:error("checkUnprocessedPhotoIds failed: " .. tostring(err))
		return nil, err
	end
	return (result and result.photo_ids) or {}, nil
end

---
-- Learns the photographer's culling style from their own decisions.
-- @param labels table Array of { photo_id, flag (-1/0/1), rating (0-5), own (boolean) }.
-- @param preset string|nil Culling preset to rank them with ("auto" when nil).
-- @return table|nil The model summary ({ pairs, groups, agreement, default_agreement, used }),
--         or nil plus the error, which says what to do.
function SearchIndexAPI.learnCullingStyle(labels, preset)
	local result, err =
		_request("POST", SearchIndexAPI.url("CULL_TASTE"), { labels = labels, culling_preset = preset or "auto" }, 1800)
	if err then
		log:error("learnCullingStyle failed: " .. tostring(err))
		return nil, err
	end
	return result and result.model or nil, nil
end

---
-- The learned culling style, if any.
-- @return table|nil The model summary or nil when none was learned, plus an error.
function SearchIndexAPI.cullingStyleStatus()
	local result, err = _request("GET", SearchIndexAPI.url("CULL_TASTE"), nil, 30)
	if err then
		return nil, err
	end
	return result and result.model or nil, nil
end

---
-- Forgets the learned culling style.
-- @return boolean|nil Whether one was deleted, plus an error.
function SearchIndexAPI.forgetCullingStyle()
	local result, err = _request("DELETE", SearchIndexAPI.url("CULL_TASTE"), nil, 30)
	if err then
		return nil, err
	end
	return result and result.deleted == true, nil
end

---
-- Find photos similar to the given photo by perceptual hash (and optionally CLIP).
-- @param photoId string Reference photo ID (must be indexed with phash).
-- @param options table Optional: scope_photo_ids (table), max_results (number), phash_max_hamming (number), use_clip (boolean), catalog_id (string).
-- @return table|nil { results = { { photo_id, phash_distance, clip_distance }, ... } }, or nil, err
--
function SearchIndexAPI.findSimilarImages(photoId, options)
	if not photoId or type(photoId) ~= "string" or photoId:match("^%s*$") then
		return nil, "photo_id required"
	end
	options = options or {}
	local body = {
		photo_id = photoId,
		max_results = options.max_results or 100,
		phash_max_hamming = options.phash_max_hamming or 10,
		use_clip = options.use_clip ~= false,
		similarity_mode = options.similarity_mode or "phash",
	}
	if options.scope_photo_ids and type(options.scope_photo_ids) == "table" and #options.scope_photo_ids > 0 then
		body.scope_photo_ids = options.scope_photo_ids
	end
	local cid = getCatalogId()
	if cid then
		body.catalog_id = cid
	end
	log:info(
		"findSimilarImages: photo_id=%s max_results=%s phash_max_hamming=%s scope=%s",
		photoId,
		body.max_results,
		body.phash_max_hamming,
		body.scope_photo_ids and (#body.scope_photo_ids .. " ids") or "all"
	)
	local result, err = _request("POST", SearchIndexAPI.url("FIND_SIMILAR"), body, 120)
	if err then
		log:error("findSimilarImages failed: " .. tostring(err))
		return nil, err
	end
	local count = (result and result.results and #result.results) or 0
	log:info("findSimilarImages: got %s similar photo(s)", count)
	return result
end

function SearchIndexAPI.removePhotoId(photoId)
	local url = SearchIndexAPI.url("REMOVE")
	local body = { photo_id = photoId }
	log:trace("Removing photo_id: " .. photoId)

	local _, err = _request("POST", url, body)
	if not err then
		return true
	else
		ErrorHandler.handleError("Remove UUID failed", err)
		return false
	end
end

function SearchIndexAPI.removeUUID(uuid)
	return SearchIndexAPI.removePhotoId(uuid)
end

--- Remove only AI-generated metadata for a photo (keeps embeddings so the photo stays in the index).
--- Use when the user discards a suggestion in the review dialog so they can regenerate later.
function SearchIndexAPI.removePhotoMetadata(photoId)
	local url = SearchIndexAPI.url("REMOVE_METADATA")
	local body = { photo_id = photoId }
	log:trace("Removing metadata for photo_id: " .. photoId)

	local _, err = _request("POST", url, body)
	if not err then
		return true
	else
		ErrorHandler.handleError("Remove metadata failed", err)
		return false
	end
end

---
-- Every backend photo ID in the active catalog, for the index cleanup.
--
-- Cached identities are read as they are, without touching any file: the ID
-- the backend knows a photo by is the one cached when it was indexed, even if
-- the original has changed or is offline since. Only photos with no cached
-- identity yet (imported since) are resolved, which caches theirs, so each
-- photo costs that once.
-- @param progressScope LrProgressScope
-- @return table|nil list of IDs; nil, error message on failure ("canceled" when canceled)
--
local function catalogInventory(progressScope)
	local catalog = LrApplication.activeCatalog()
	local allPhotos = catalog:getAllPhotos()
	local total = #allPhotos
	local function progress(done, caption)
		progressScope:setPortionComplete(done, total)
		progressScope:setCaption(caption)
	end

	local ids = {}
	if not shouldUseGlobalPhotoId() then
		local uuids = catalog:batchGetRawMetadata(allPhotos, { "uuid" })
		for _, photo in ipairs(allPhotos) do
			local uuid = uuids[photo] and uuids[photo].uuid
			if Util.nilOrEmpty(uuid) then
				return nil, "Could not resolve photo identity for cleanup: Photo UUID is missing"
			end
			ids[#ids + 1] = uuid
		end
		return ids
	end

	local byId, uncached = Util.indexCachedPhotoIds(catalog, allPhotos, function(done)
		progress(done, string.format("Reading photo IDs: %d of %d", done, total))
	end)
	if progressScope:isCanceled() then
		return nil, "canceled"
	end
	for id in pairs(byId) do
		ids[#ids + 1] = id
	end
	local cachedCount = total - #uncached
	local newIds, idErr = getPhotoIdsForPhotos(uncached, {
		isCanceled = function()
			return progressScope:isCanceled()
		end,
		onProgress = function(done, count)
			progress(cachedCount + done, string.format("Identifying new photos: %d of %d", done, count))
		end,
	})
	if not newIds then
		if idErr == "canceled" then
			return nil, "canceled"
		end
		-- An incomplete inventory would release the photos it misses.
		return nil, "Could not resolve photo identity for cleanup: " .. tostring(idErr)
	end
	for _, photoId in ipairs(newIds) do
		ids[#ids + 1] = photoId
	end
	return ids
end

---
-- The index cleanup: lets the backend know every photo in this catalog, so it
-- releases the indexed photos that are no longer in it. A photo another
-- catalog still has stays indexed there. One in no catalog is deleted for good
-- after a grace period (`grace_days`), unless it comes back before that.
--
-- When the cleanup would release more than half of what the catalog has
-- indexed, the backend changes nothing and asks for confirmation instead; pass
-- `confirmLargeRemoval` to go ahead.
--
-- @param options table|nil { progressScope = LrProgressScope|nil, confirmLargeRemoval = boolean|nil,
--   skipWhileMigrating = boolean|nil }
-- @return true, table backend result ({ disassociated, orphaned, readopted, purged, waiting,
--   next_purge_at, grace_days, warnings, ... })
-- @return false, string error message ("canceled" when canceled),
--   table|nil { needsConfirmation = true, wouldRemove = n, indexed = n } when held back,
--   or { migrationPending = true } when skipped (see skipWhileMigrating)
--
function SearchIndexAPI.syncCleanup(options)
	options = options or {}
	-- The automatic run must neither start the one-time photo claim nor sit
	-- waiting up to dbMigrationWaitTimeoutSeconds for it (#506): on a large
	-- catalog that claim is long, and the run was never asked for.
	if options.skipWhileMigrating and SearchIndexAPI.catalogMigrationsPending() then
		log:info("syncCleanup: skipped, the catalog's one-time photo claim has not finished yet")
		return false, "The catalog's one-time photo claim has not finished yet", { migrationPending = true }
	end
	local catalogId = getCatalogId()
	if not catalogId then
		log:warn("syncCleanup: no catalog identifier")
		return false, "No catalog identifier"
	end

	if not SearchIndexAPI.pingServer() then
		return false, "Backend not reachable"
	end

	local ownScope = options.progressScope == nil
	local progressScope = options.progressScope
		or LrProgressScope({
			title = "Cleaning up the search index",
			functionContext = nil,
		})
	local function finish(...)
		if ownScope then
			progressScope:done()
		end
		return ...
	end

	local photoIds, inventoryErr = catalogInventory(progressScope)
	if not photoIds then
		return finish(false, inventoryErr)
	end
	if progressScope:isCanceled() then
		return finish(false, "canceled")
	end
	progressScope:setCaption("Removing deleted photos from the index...")
	-- Cleanup is a complete inventory, not an additive claim. Sending batches
	-- would disassociate every photo outside each batch (and an empty catalog
	-- must still be sent so its former associations can be removed).
	local result, err, status, errorBody = _request("POST", SearchIndexAPI.url("SYNC_CLEANUP"), {
		catalog_id = catalogId,
		photo_ids = photoIds,
		confirm_large_removal = options.confirmLargeRemoval == true,
	}, 300)
	if err then
		if status == 409 and type(errorBody) == "table" and errorBody.needs_confirmation then
			log:warn("syncCleanup held back by the backend: " .. tostring(errorBody.error))
			return finish(false, errorBody.error, {
				needsConfirmation = true,
				wouldRemove = tonumber(errorBody.would_disassociate) or 0,
				indexed = tonumber(errorBody.checked) or 0,
			})
		end
		log:error("syncCleanup failed: " .. tostring(err))
		return finish(false, err)
	end
	result = type(result) == "table" and result or {}
	log:info(
		string.format(
			"syncCleanup finished: %d photos in catalog, %s released, %s re-adopted, %s purged, %s waiting",
			#photoIds,
			tostring(result.disassociated or 0),
			tostring(result.readopted or 0),
			tostring(result.purged or 0),
			tostring(result.waiting or 0)
		)
	)
	return finish(true, result)
end

---
-- Claim backend photos for this catalog (add catalog_id to their catalog_ids).
-- Use after migration so existing indexed photos become visible to this catalog.
-- @param progressScope LrProgressScope|nil Optional; when provided, shows progress and supports cancel.
-- @return boolean success, string|nil error message, table|nil result
--
function SearchIndexAPI.claimPhotosForCatalog(progressScope)
	-- This function is executed as one of the catalog-scoped background DB migrations.
	-- Avoid calling `getCatalogId()` here because it would wait for migrations that include
	-- this very function (self-wait / deadlock-like behavior).
	local catalogId = getCatalogIdValue()
	if not catalogId then
		return false, "No catalog identifier", nil
	end
	if not SearchIndexAPI.pingServer() then
		return false, "Backend not reachable", nil
	end
	local catalog = LrApplication.activeCatalog()
	local allPhotos = catalog:getAllPhotos()
	local totalPhotos = #allPhotos

	-- Hash phase dominates wall time (~6ms per photo); report progress against
	-- photo count so the UI doesn't sit at 0% for minutes on large catalogs.
	if progressScope then
		progressScope:setPortionComplete(0, totalPhotos)
		progressScope:setCaption(
			LOC(
				"$$$/LrGeniusAI/SearchIndexAPI/claimingPhotosPreparing=Preparing ^1 photos for this catalog...",
				tostring(totalPhotos)
			)
		)
	end
	-- Resolved in one pass whose new identities are saved a chunk per catalog
	-- write gate: one gate per photo was ~100k write transactions on a large
	-- catalog, each one a chance to collide with Lightroom's own writes (#506).
	local photoIds, idErr = getPhotoIdsForPhotos(allPhotos, {
		isCanceled = function()
			return progressScope ~= nil and progressScope:isCanceled()
		end,
		onProgress = function(done, total)
			if progressScope then
				progressScope:setPortionComplete(done, total)
				progressScope:setCaption(
					LOC(
						"$$$/LrGeniusAI/SearchIndexAPI/claimingPhotosPreparingCount=Preparing ^1 of ^2 photos...",
						tostring(done),
						tostring(total)
					)
				)
			end
		end,
	})
	if not photoIds then
		if progressScope then
			progressScope:done()
		end
		if idErr == "canceled" then
			return false, "canceled", nil
		end
		return false, "Could not resolve photo identity for claiming: " .. tostring(idErr), nil
	end
	if #photoIds == 0 then
		if progressScope then
			progressScope:done()
		end
		return true, nil, { claimed = 0, errors = 0 }
	end
	local batchSize = 2500
	local totalBatches = math.ceil(#photoIds / batchSize)
	local totalClaimed = 0
	local totalErrors = 0
	for startIdx = 1, #photoIds, batchSize do
		if progressScope then
			if progressScope:isCanceled() then
				progressScope:done()
				return false, "canceled", nil
			end
			local batchNum = math.floor((startIdx - 1) / batchSize) + 1
			progressScope:setCaption(
				LOC(
					"$$$/LrGeniusAI/SearchIndexAPI/claimingPhotosBatch=Claiming photos... batch ^1/^2",
					tostring(batchNum),
					tostring(totalBatches)
				)
			)
		end
		local stopIdx = math.min(startIdx + batchSize - 1, #photoIds)
		local batch = {}
		for j = startIdx, stopIdx do
			batch[#batch + 1] = photoIds[j]
		end
		local result, err = _request("POST", SearchIndexAPI.url("SYNC_CLAIM"), {
			catalog_id = catalogId,
			photo_ids = batch,
		}, 120)
		if err then
			if progressScope then
				progressScope:done()
			end
			return false, err, nil
		end
		if result then
			totalClaimed = totalClaimed + (result.claimed or 0)
			totalErrors = totalErrors + (result.errors or 0)
		end
	end
	if progressScope then
		progressScope:setPortionComplete(totalPhotos, totalPhotos)
	end
	local result = { claimed = totalClaimed, errors = totalErrors }
	if totalErrors > 0 then
		return false,
			"The backend could not claim "
				.. tostring(totalErrors)
				.. " photos. Retry claiming after checking the backend.",
			result
	end
	return true, nil, result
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
							local photoId, photoIdErr = getPhotoIdForPhoto(photo)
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
						local nextId = getPhotoIdForPhoto(nextPhoto)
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
					local photoId, photoIdErr = getPhotoIdForPhoto(photo)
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
							if exportedPhotoPath == nil then
								exportedPhotoPath = SearchIndexAPI.exportPhotoForIndexing(photo)
							end
							if exportedPhotoPath then
								log:trace("Using exported JPEG for " .. filename)
								success, indexResponse =
									SearchIndexAPI.analyzeAndIndexPhoto(photoId, exportedPhotoPath, photoOptions)
								LrFileUtils.delete(exportedPhotoPath)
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
		local unreached = numPhotos - stats.processed
		if unreached > 0 then
			stats.failed = stats.failed + unreached
			stats.processed = stats.processed + unreached
			table.insert(
				errorMessages,
				string.format(
					"%d photo(s) were not indexed because the run stopped early. Run Analyze & Index on them again.",
					unreached
				)
			)
		end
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

			local photoId = getPhotoIdForPhoto(photo)
			local metadata = {
				photo_id = photoId,
				caption = photo:getFormattedMetadata("caption"),
				title = photo:getFormattedMetadata("title"),
				keywords = MetadataManager.getPhotoKeywordHierarchy(photo),
				alt_text = photo:getFormattedMetadata("altTextAccessibility"),
			}
			if type(metadata.photo_id) ~= "string" or metadata.photo_id == "" then
				stats.failed = stats.failed + 1
				stats.processed = stats.processed + 1
				log:error(
					"Skipping metadata import for photo due to missing photo_id: "
						.. (photo:getFormattedMetadata("fileName") or "unknown")
				)
				table.insert(errorMessages, "Some photos have no photo ID, so their metadata was not imported.")
				if shouldUpdateProgress then
					progressScope:setPortionComplete(stats.processed, numPhotos)
				end
			else
				table.insert(metadataBatch, metadata)
			end

			if #metadataBatch > 0 and (#metadataBatch >= batchSize or i == numPhotos) then
				local importBody = { metadata_items = metadataBatch }
				local importCid = getCatalogId()
				if importCid then
					importBody.catalog_id = importCid
				end
				local response, requestErr = _request("POST", SearchIndexAPI.url("IMPORT_METADATA"), importBody)
				if response ~= nil and response.status == "processed" then
					stats.success = stats.success + #metadataBatch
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
		return "canceled", stats.processed, stats.failed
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

function SearchIndexAPI.pingServer()
	local url = SearchIndexAPI.url("PING")
	local result, hdrs = LrHttp.get(url)
	local status = (type(hdrs) == "number") and hdrs or (type(hdrs) == "table" and hdrs.status) or nil
	if status == 200 and result == "pong" then
		return true
	else
		return false
	end
end

function SearchIndexAPI.isBackendOnLocalhost()
	local url = getBaseUrl()
	return not not (url:match("^https?://127%.0%.0%.1") or url:match("^https?://localhost"))
end

function SearchIndexAPI.downloadDatabaseBackup()
	local url = SearchIndexAPI.url("DB_BACKUP")
	log:info("downloadDatabaseBackup: start, url=" .. tostring(url))
	local outputPath = LrDialogs.runSavePanel({
		title = "Save database backup",
		prompt = "Save Backup",
		canCreateDirectories = true,
		requiredFileType = "zip",
	})
	log:info(
		"downloadDatabaseBackup: save panel returned type="
			.. tostring(type(outputPath))
			.. " value="
			.. tostring(outputPath)
	)

	if not outputPath or outputPath == "" then
		log:info("Database backup download canceled by user")
		return nil, "canceled"
	end

	if type(outputPath) ~= "string" then
		local err = "Save panel returned unexpected type for outputPath: " .. tostring(type(outputPath))
		log:error("downloadDatabaseBackup: " .. err)
		return false, err
	end

	if not outputPath:lower():match("%.zip$") then
		outputPath = outputPath .. ".zip"
	end

	log:info("Downloading database backup from " .. url .. " to " .. outputPath)

	-- POST, not GET: the backend registers this route as POST only (taking a
	-- backup also retains a copy on disk), and a GET here answers 405.
	-- Empty table as body so `_request` can inject db_path; no timeout (avoids
	-- an SDK crash); raw = true because the response is a binary zip.
	local responseBody, hdrs = _request("POST", url, {}, nil, { raw = true })
	if responseBody == nil then
		local err = hdrs or "Backup download failed"
		log:error("downloadDatabaseBackup: " .. tostring(err))
		return false, err
	end
	local status = (type(hdrs) == "number") and hdrs or (type(hdrs) == "table" and hdrs.status) or nil
	log:info(
		"downloadDatabaseBackup: HTTP finished, status="
			.. tostring(status)
			.. ", hdrsType="
			.. tostring(type(hdrs))
			.. ", bodyType="
			.. tostring(type(responseBody))
			.. ", bodyLen="
			.. tostring(type(responseBody) == "string" and #responseBody or "n/a")
	)
	if status == nil or status < 200 or status >= 300 then
		local err = "Backup download failed. HTTP status: " .. tostring(status or "unknown")
		if type(responseBody) == "string" and #responseBody > 0 then
			local ok, decoded = LrTasks.pcall(function()
				return JSON:decode(responseBody)
			end)
			log:info(
				"downloadDatabaseBackup: error response JSON decode ok="
					.. tostring(ok)
					.. ", decodedType="
					.. tostring(type(decoded))
			)
			if ok and type(decoded) == "table" and decoded.error then
				err = err .. " - " .. tostring(decoded.error)
			end
		elseif responseBody ~= nil then
			err = err .. " - rawBody(" .. tostring(type(responseBody)) .. "): " .. tostring(responseBody)
		end
		log:error(err)
		return false, err
	end

	local file, openErr = io.open(outputPath, "wb")
	if not file then
		local err = "Could not create backup file: " .. tostring(openErr)
		log:error(err)
		return false, err
	end

	local dataToWrite = responseBody
	if dataToWrite == nil then
		dataToWrite = ""
	elseif type(dataToWrite) ~= "string" then
		log:warn(
			"downloadDatabaseBackup: responseBody is not a string, converting via tostring. type="
				.. tostring(type(dataToWrite))
		)
		dataToWrite = tostring(dataToWrite)
	end

	local writeOk, writeErr = LrTasks.pcall(function()
		file:write(dataToWrite)
	end)
	if not writeOk then
		file:close()
		local err = "Could not write backup file: " .. tostring(writeErr)
		log:error("downloadDatabaseBackup: " .. err)
		return false, err
	end
	file:close()

	if not LrFileUtils.exists(outputPath) then
		local err = "Backup file was not created."
		log:error(err)
		return false, err
	end

	log:info(
		"Database backup downloaded successfully: " .. outputPath .. " (writtenBytes=" .. tostring(#dataToWrite) .. ")"
	)
	return true, outputPath
end

-- -----------------------------
-- Structured backend lifecycle
-- -----------------------------
local SERVER_PID_FILENAME = "lrgenius-server.pid"
local SERVER_OK_FILENAME = "lrgenius-server.OK"
local SERVER_LOCK_FILENAME = "lrgenius-server.lock"

local serverStartInProgress = false

local function getServerControlDir()
	-- Backend writes pid/OK/lock files next to the catalog.
	return LrPathUtils.parent(LrApplication.activeCatalog():getPath())
end

local function getDbPath()
	local custom = prefs.dbStoragePath
	if custom and custom:gsub("^%s*(.-)%s*$", "%1") ~= "" then
		return LrPathUtils.child(custom:gsub("^%s*(.-)%s*$", "%1"), "lrgenius.db")
	end
	return LrPathUtils.child(getServerControlDir(), "lrgenius.db")
end

local function getServerPidFilePath()
	return LrPathUtils.child(getServerControlDir(), SERVER_PID_FILENAME)
end

local function getServerOkFilePath()
	return LrPathUtils.child(getServerControlDir(), SERVER_OK_FILENAME)
end

local function getServerLockFilePath()
	return LrPathUtils.child(getServerControlDir(), SERVER_LOCK_FILENAME)
end

local function cleanupServerPidAndOkFiles()
	local pidPath = getServerPidFilePath()
	local okPath = getServerOkFilePath()
	if LrFileUtils.exists(pidPath) then
		LrTasks.pcall(function()
			LrFileUtils.delete(pidPath)
		end)
	end
	if LrFileUtils.exists(okPath) then
		LrTasks.pcall(function()
			LrFileUtils.delete(okPath)
		end)
	end
end

local function readPidFromPidFile()
	local pidFilePath = getServerPidFilePath()
	local pidFile = io.open(pidFilePath, "r")
	if not pidFile then
		return nil
	end
	local pid = pidFile:read("*l")
	pidFile:close()
	if not pid then
		return nil
	end
	return tonumber(pid)
end

local function isPidAlive(pid)
	if not pid then
		return false
	end
	if MAC_ENV then
		-- Exit code 0 => process exists
		local cmd = "ps -p " .. tostring(pid) .. " >/dev/null 2>&1"
		local rc = LrTasks.execute(cmd)
		return rc == 0
	end
	if WIN_ENV then
		-- Best-effort (avoid brittle parsing of tasklist output)
		local cmd = 'tasklist /FI "PID eq ' .. tostring(pid) .. '" | findstr /I "' .. tostring(pid) .. '" >NUL'
		local rc = LrTasks.execute(cmd)
		return rc == 0
	end
	return false
end

local function acquireStartLock(lockStaleSeconds)
	if serverStartInProgress then
		return false
	end
	lockStaleSeconds = lockStaleSeconds or 120

	local lockPath = getServerLockFilePath()
	if LrFileUtils.exists(lockPath) then
		local lockFile = io.open(lockPath, "r")
		local content = lockFile and lockFile:read("*a") or ""
		if lockFile then
			lockFile:close()
		end

		local ts = content:match("ts=(%d+)")
		local tsN = tonumber(ts)
		if tsN and (os.time() - tsN) < lockStaleSeconds then
			-- Another start attempt is still considered fresh.
			return false
		else
			-- Stale lock: remove it.
			LrTasks.pcall(function()
				LrFileUtils.delete(lockPath)
			end)
		end
	end

	local f = io.open(lockPath, "w")
	if not f then
		return false
	end
	f:write("ts=" .. tostring(os.time()))
	f:close()

	serverStartInProgress = true
	return true
end

local function releaseStartLock()
	serverStartInProgress = false
	local lockPath = getServerLockFilePath()
	if LrFileUtils.exists(lockPath) then
		LrTasks.pcall(function()
			LrFileUtils.delete(lockPath)
		end)
	end
end

function SearchIndexAPI.shutdownServer(opts)
	opts = opts or {}
	local graceSeconds = opts.graceSeconds or 10
	local pollIntervalSeconds = opts.pollIntervalSeconds or 0.5
	local shutdownRequestTimeoutSeconds = opts.shutdownRequestTimeoutSeconds or 5

	if not SearchIndexAPI.pingServer() then
		log:trace("Search index server is not running (or unreachable)")
		cleanupServerPidAndOkFiles()
		return true
	end

	local url = SearchIndexAPI.url("SHUTDOWN")
	log:trace("Requesting graceful backend shutdown")

	-- /shutdown returns JSON, so we can go through _request() decoding.
	LrTasks.pcall(function()
		_request("POST", url, {}, shutdownRequestTimeoutSeconds)
	end)

	local deadline = LrDate.currentTime() + graceSeconds
	while LrDate.currentTime() < deadline do
		if not SearchIndexAPI.pingServer() then
			cleanupServerPidAndOkFiles()
			return true
		end
		LrTasks.sleep(pollIntervalSeconds)
	end

	log:trace("Graceful shutdown timed out; escalating to kill")
	return SearchIndexAPI.killServer({ killMode = "force", forceWaitSeconds = opts.forceWaitSeconds or 10 })
end

function SearchIndexAPI.unloadResources()
	local url = SearchIndexAPI.url("UNLOAD")
	log:trace("Requesting backend model unload")
	local status, response = LrTasks.pcall(function()
		return _request("POST", url, {}, 10) -- 10s timeout
	end)
	if status and response then
		log:trace("Backend models unloaded successfully")
		return true
	else
		log:warn("Failed to unload backend models: " .. tostring(response))
		return false
	end
end

function SearchIndexAPI.restartBackend()
	local url = SearchIndexAPI.url("RESTART")
	log:info("Requesting backend restart via API")
	local _, err = _request("POST", url, {}, 5)
	if err then
		log:error("Failed to request backend restart: " .. tostring(err))
		return false, err
	end

	-- Wait a bit and then ping until back
	LrTasks.sleep(2)
	local deadline = LrDate.currentTime() + 60
	while LrDate.currentTime() < deadline do
		if SearchIndexAPI.pingServer() then
			log:info("Backend restarted successfully")
			local dbPath = getDbPath()
			SearchIndexAPI.initializeCatalog(dbPath)
			return true
		end
		LrTasks.sleep(1)
	end
	return false, "Restart timeout"
end

function SearchIndexAPI.initializeCatalog(dbPath)
	if not SearchIndexAPI.isLocalBackend() then
		log:info("Skipping catalog initialization for remote backend.")
		return true
	end

	if not dbPath then
		dbPath = getDbPath()
	end

	local url = SearchIndexAPI.url("INITIALIZE")
	log:info("Initializing catalog database at backend: " .. tostring(dbPath))
	local response, err = _request("POST", url, { db_path = dbPath }, 10)

	if response and (response.status == "success" or response.status == "already_initialized") then
		log:info("Backend initialized successfully for database: " .. tostring(dbPath))
		return true
	else
		log:error(
			"Failed to initialize backend for catalog: "
				.. tostring(err or (response and response.error) or "Unknown error")
		)
		return false, err or (response and response.error)
	end
end

function SearchIndexAPI.killServer(opts)
	opts = opts or {}
	local killMode = opts.killMode or "force" -- "force" => SIGKILL on unix
	local forceWaitSeconds = opts.forceWaitSeconds or 10
	local pollIntervalSeconds = opts.pollIntervalSeconds or 0.5

	local pid = readPidFromPidFile()
	if not pid then
		-- Without a pid file, we can only do a best-effort ping check.
		if not SearchIndexAPI.pingServer() then
			cleanupServerPidAndOkFiles()
			return true
		end
		log:error("killServer: no PID available; cannot force kill safely.")
		return false
	end

	if not isPidAlive(pid) then
		cleanupServerPidAndOkFiles()
		return true
	end

	local killCmd
	if WIN_ENV then
		killCmd = "taskkill /PID " .. tostring(pid) .. " /F"
	elseif MAC_ENV then
		if killMode == "force" then
			killCmd = "kill -9 " .. tostring(pid)
		else
			killCmd = "kill " .. tostring(pid)
		end
	else
		log:error("killServer: unsupported platform for pid kill")
		return false
	end

	log:trace("Forcing backend process kill: " .. tostring(killCmd))
	local rc = LrTasks.execute(killCmd)
	if rc ~= 0 then
		log:error("killServer: kill command exit code: " .. tostring(rc))
	end

	local deadline = LrDate.currentTime() + forceWaitSeconds
	while LrDate.currentTime() < deadline do
		if not SearchIndexAPI.pingServer() then
			cleanupServerPidAndOkFiles()
			return true
		end
		LrTasks.sleep(pollIntervalSeconds)
	end

	cleanupServerPidAndOkFiles()
	return false
end

function SearchIndexAPI.startServer(opts)
	opts = opts or {}
	local readyTimeoutSeconds = opts.readyTimeoutSeconds or 60
	local lockStaleSeconds = opts.lockStaleSeconds or 120

	if SearchIndexAPI.pingServer() then
		log:trace("Search index server is already running, triggering initialization")
		local dbPath = getDbPath()
		if SearchIndexAPI.initializeCatalog(dbPath) then
			return true
		end
		return false
	end

	if not SearchIndexAPI.isLocalBackend() then
		log:trace("Backend URL points to remote server, skipping local server start")
		return false
	end

	if not acquireStartLock(lockStaleSeconds) then
		log:trace("Backend start lock is active; another start attempt may be in progress")
		return false
	end

	local dbPath = getDbPath()

	-- Make sure we don't leave the lock behind on early returns.
	local ok, startResult = LrTasks.pcall(function()
		-- If pid/OK are stale, clean them before starting.
		local pid = readPidFromPidFile()
		if pid and not isPidAlive(pid) then
			cleanupServerPidAndOkFiles()
		end

		-- Check standard system locations first (if installed via PKG/EXE)
		local serverBinary = nil
		if MAC_ENV then
			serverBinary = "/Applications/LrGeniusAI/Server/lrgenius-server"
		elseif WIN_ENV then
			serverBinary = "C:\\Program Files\\LrGeniusAI\\backend\\lrgenius-server.cmd"
		end

		-- Fallback to plugin-local binary (development or old installs)
		if not serverBinary or not LrFileUtils.exists(serverBinary) then
			local serverDir = LrPathUtils.child(LrPathUtils.parent(_PLUGIN.path), "lrgenius-server")
			serverBinary = LrPathUtils.child(serverDir, "lrgenius-server")
			if WIN_ENV then
				local serverLauncherCmd = serverBinary .. ".cmd"
				local serverExe = serverBinary .. ".exe"
				if LrFileUtils.exists(serverLauncherCmd) then
					serverBinary = serverLauncherCmd
				else
					serverBinary = serverExe
				end
			end
		end

		if not LrFileUtils.exists(serverBinary) then
			log:error(tostring(serverBinary) .. " not found. Not trying to start server")
			return false
		end

		local startServerCmd
		local serverDir = LrPathUtils.parent(serverBinary)
		if WIN_ENV then
			-- `start /b` detaches the backend so it keeps running without a
			-- console window of its own.
			startServerCmd = 'start /b /d "'
				.. serverDir
				.. '" "" "'
				.. tostring(serverBinary)
				.. '" --db-path "'
				.. dbPath
				.. '"'
		elseif MAC_ENV then
			if serverBinary:match("^/Applications") then
				-- System install: use launchctl to trigger the system-wide service
				startServerCmd = "launchctl kickstart -k gui/$(id -u)/com.lrgenius.server"
			else
				-- Local/Dev fallback
				local envPrefix = "KMP_DUPLICATE_LIB_OK=TRUE "
				startServerCmd = envPrefix .. 'bash "' .. tostring(serverBinary) .. '" --db-path "' .. dbPath .. '"'
			end
		else
			-- Unknown platform fallback
			local envPrefix = "KMP_DUPLICATE_LIB_OK=TRUE "
			startServerCmd = envPrefix .. 'bash "' .. tostring(serverBinary) .. '" --db-path "' .. dbPath .. '"'
		end

		log:trace("Trying to start search index server with command: " .. tostring(startServerCmd))
		LrTasks.startAsyncTask(function()
			local result = LrTasks.execute(startServerCmd)
			log:trace("Search index server start command exit code: " .. tostring(result))
		end)

		local deadline = LrDate.currentTime() + readyTimeoutSeconds
		while LrDate.currentTime() < deadline do
			if SearchIndexAPI.pingServer() then
				log:trace("Search index server is running")
				-- Initialize with current catalog
				if SearchIndexAPI.initializeCatalog(dbPath) then
					SearchIndexAPI.checkServerHealth()
					return true
				end
			end
			LrTasks.sleep(0.5)
		end

		log:trace("Search index server did not become ready or initialize within timeout")

		-- Diagnose failure
		local diag = SearchIndexAPI.diagnoseStartupFailure()
		if diag.binaryMissing then
			log:error(
				LOC(
					"$$$/LrGeniusAI/Diagnostics/BinaryMissing=The backend server binary is missing from the plugin folder."
				)
			)
		elseif diag.portBusy then
			log:error(LOC("$$$/LrGeniusAI/Diagnostics/PortBusy=Port 19819 is already in use by another application."))
		end
		if diag.logSnippet then
			log:error(LOC("$$$/LrGeniusAI/Diagnostics/LogSnippet=Recent server errors:") .. "\n" .. diag.logSnippet)
		end
		return false
	end)

	releaseStartLock()

	if not ok then
		log:error("startServer: unexpected error: " .. tostring(startResult))
		return false
	end

	return startResult == true
end

_requestMultipart = function(url, mimeChunks, timeout)
	-- Mirror _request's auto-bind so multipart endpoints also recover after a
	-- backend restart. Multipart doesn't carry a JSON body, so use the query
	-- string — the server's middleware reads either form.
	if SearchIndexAPI.isLocalBackend() and not url:match("[?&]db_path=") then
		local dbPath = getDbPath()
		if dbPath then
			local sep = url:find("?", 1, true) and "&" or "?"
			url = url .. sep .. "db_path=" .. _urlEncode(dbPath)
		end
	end

	log:trace(
		"_requestMultipart start: url="
			.. tostring(url)
			.. " timeout="
			.. tostring(timeout)
			.. " chunks="
			.. tostring(type(mimeChunks) == "table" and #mimeChunks or "n/a")
	)
	local result, hdrs = LrHttp.postMultipart(url, mimeChunks, withAuthHeader(), timeout)
	log:trace(
		"_requestMultipart raw return: resultType="
			.. tostring(type(result))
			.. " resultLen="
			.. tostring(type(result) == "string" and #result or "n/a")
			.. " hdrsType="
			.. tostring(type(hdrs))
	)

	-- hdrs kann Tabelle mit .status oder (in einigen LR-Versionen) direkt die Status-Nummer sein
	local status = (type(hdrs) == "number") and hdrs or (type(hdrs) == "table" and hdrs.status) or nil
	log:trace("_requestMultipart interpreted status: " .. tostring(status))
	if status ~= nil and status >= 200 and status < 300 then
		if result and #result > 0 then
			local ok, decodedOrErr = LrTasks.pcall(function()
				return JSON:decode(result)
			end)
			if not ok then
				log:error("_requestMultipart JSON decode failed: " .. tostring(decodedOrErr))
				return nil, "Invalid JSON response from server"
			end
			log:trace(
				"_requestMultipart decode success: decodedType="
					.. tostring(type(decodedOrErr))
					.. " hasStatus="
					.. tostring(type(decodedOrErr) == "table" and decodedOrErr.status or "n/a")
			)
			return decodedOrErr
		end
		log:trace("_requestMultipart success with empty body")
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
		log:error(err_msg)
		return nil, err_msg
	end
end

-- Percent-encodes a string for safe inclusion in a URL query value.
_urlEncode = function(s)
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
		local dbPath = getDbPath()
		if dbPath then
			if method == "GET" then
				if not url:match("[?&]db_path=") then
					local sep = url:find("?", 1, true) and "&" or "?"
					url = url .. sep .. "db_path=" .. _urlEncode(dbPath)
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
	local extraHeaders = withAuthHeader(type(options.headers) == "table" and options.headers or {})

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
		log:error("_request network error: " .. tostring(err))
		return nil, tostring(err)
	end

	local status = (type(hdrs) == "number") and hdrs or (type(hdrs) == "table" and hdrs.status) or nil
	if status ~= nil and status >= 200 and status < 300 then
		if options.raw then
			return result, hdrs
		end
		if result and #result > 0 then
			-- log:trace("_request: decoding JSON result of length " .. #result)
			local ok2, decoded = LrTasks.pcall(JSON.decode, JSON, result)
			if ok2 and decoded ~= nil then
				return decoded
			elseif ok2 then
				log:error("_request: server returned a null JSON body | URL: " .. tostring(url))
				return nil, "The backend returned an empty JSON body."
			else
				local snippet = sanitizeForLog(tostring(result):sub(1, 1000))
				log:error(
					"_request: JSON decode failed: "
						.. tostring(decoded)
						.. " | URL: "
						.. tostring(url)
						.. " | Raw Snippet: "
						.. snippet
				)
				return nil, "JSON decode failed: " .. tostring(decoded)
			end
		end
		return {}
	else
		log:trace("_request: status=" .. tostring(status) .. " type(hdrs)=" .. type(hdrs))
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
		if not options.quiet then
			log:error(err_msg)
		end
		-- The status and the decoded error body ride along for callers that
		-- branch on them (the agent bridge re-registers on a 401); everyone
		-- else reads two values as before.
		return nil, err_msg, status, errorBody
	end
end

_request = function(method, url, body, timeout, options)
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

---
-- Gets photos that need processing for "New or unprocessed photos" scope.
-- When taskOptions is provided, uses backend to check which photos lack the selected tasks' data.
-- When taskOptions is nil, falls back to legacy behavior: photos not in index (with embeddings).
-- @param taskOptions table|nil { enableEmbeddings, enableMetadata, enableFaces, enableSpecies, regenerateMetadata }
-- @param lookupProgressScope LrProgressScope|nil Optional progress for "looking up which photos need processing".
-- @return boolean success, table photosToProcess
--
function SearchIndexAPI.getMissingPhotosFromIndex(taskOptions, lookupProgressScope)
	local allPhotos = PhotoSelector.getPhotosInScope("all")
	if allPhotos == nil then
		ErrorHandler.handleError("No photos found in catalog", "Something went wrong")
		return false, {}
	end

	local totalCatalog = #allPhotos
	local function updateLookupProgress(current, total)
		if lookupProgressScope and not lookupProgressScope:isCanceled() then
			lookupProgressScope:setPortionComplete(current, total)
			lookupProgressScope:setCaption(
				LOC(
					"$$$/LrGeniusAI/AnalyzeAndIndex/LookupProgress=Looking up which photos need processing... ^1/^2",
					tostring(current),
					tostring(total)
				)
			)
		end
	end

	-- New behavior: use backend to check which photos need processing based on selected tasks
	if taskOptions and type(taskOptions) == "table" then
		if lookupProgressScope then
			lookupProgressScope:setCaption(
				LOC("$$$/LrGeniusAI/AnalyzeAndIndex/LookupPhase1=Preparing catalog photos for lookup...")
			)
			lookupProgressScope:setPortionComplete(0, totalCatalog)
		end

		local photoIds, idErr = getPhotoIdsForPhotos(allPhotos, {
			isCanceled = function()
				return lookupProgressScope ~= nil and lookupProgressScope:isCanceled()
			end,
			onProgress = updateLookupProgress,
		})
		if not photoIds then
			if idErr ~= "canceled" then
				ErrorHandler.handleError("Could not check unprocessed photos", tostring(idErr))
			end
			return false, {}
		end
		if #photoIds == 0 then
			return true, {}
		end

		if lookupProgressScope then
			lookupProgressScope:setCaption(
				LOC("$$$/LrGeniusAI/AnalyzeAndIndex/LookupPhase2=Checking server for unprocessed photos...")
			)
		end

		local tasks = {}
		if taskOptions.enableEmbeddings then
			table.insert(tasks, "embeddings")
		end
		if taskOptions.enableMetadata then
			table.insert(tasks, "metadata")
		end
		if taskOptions.enableFaces then
			table.insert(tasks, "faces")
		end
		-- Every task of the run has to be named: the backend reads an empty
		-- list as "embeddings", so a species-only run found nothing to do in
		-- a catalog whose embeddings were complete.
		if taskOptions.enableSpecies then
			table.insert(tasks, "species")
		end

		local body = {
			photo_ids = photoIds,
			tasks = tasks,
			regenerate_metadata = taskOptions.regenerateMetadata or false,
		}
		local checkCid = getCatalogId()
		if checkCid then
			body.catalog_id = checkCid
		end
		local result, err = _request("POST", SearchIndexAPI.url("CHECK_UNPROCESSED"), body)
		if err then
			ErrorHandler.handleError("Failed to check unprocessed photos", err)
			return false, {}
		end

		local needingPhotoIds = result and (result.photo_ids or result.uuids) or {}
		local photoIdSet = {}
		for _, pid in ipairs(needingPhotoIds) do
			photoIdSet[pid] = true
		end

		if lookupProgressScope then
			lookupProgressScope:setCaption(
				LOC("$$$/LrGeniusAI/AnalyzeAndIndex/LookupPhase3=Matching photos to process...")
			)
			lookupProgressScope:setPortionComplete(0, totalCatalog)
		end

		-- The IDs from the first pass, in the same order: resolving the catalog
		-- a second time would only repeat the work.
		local photosToProcess = {}
		for i, photo in ipairs(allPhotos) do
			if lookupProgressScope and lookupProgressScope:isCanceled() then
				return false, {}
			end
			if photoIdSet[photoIds[i]] then
				table.insert(photosToProcess, photo)
			end
		end
		updateLookupProgress(totalCatalog, totalCatalog)
		return true, photosToProcess
	end

	-- Legacy: photos not in index (optionally requiring real embeddings)
	local requireEmbeddings = (taskOptions == true)
	local indexedPhotoIds, err = SearchIndexAPI.getAllIndexedPhotoIds(requireEmbeddings)
	if err then
		ErrorHandler.handleError("Failed to retrieve indexed photos", err)
		return false, {}
	end

	local photoIds, idErr = getPhotoIdsForPhotos(allPhotos)
	if not photoIds then
		ErrorHandler.handleError("Could not check unprocessed photos", tostring(idErr))
		return false, {}
	end
	local photosToProcess = {}
	for i, photo in ipairs(allPhotos) do
		if not Util.table_contains(indexedPhotoIds, photoIds[i]) then
			table.insert(photosToProcess, photo)
		end
	end
	return true, photosToProcess
end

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
	local startResp, startErr = _request("POST", startUrl, body, 30)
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

		local poll, pollErr = _request("GET", statusUrl, nil, 15)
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
	local result, err = _request("POST", url, { merges = merges }, 60)
	if err then
		log:error("applyKeywordMerges failed: " .. tostring(err))
		return nil, err
	end
	return result
end

-- Run face clustering to group similar faces into persons.
-- @param distanceThreshold number Optional cosine distance; default 0.5. Use 0.45 if over-merge; 0.55-0.65 if same person split.
-- @return table|nil { status, person_count, face_count, updated } or nil, err
function SearchIndexAPI.clusterFaces(distanceThreshold)
	local url = SearchIndexAPI.url("FACES_CLUSTER")
	local body = {}
	if distanceThreshold and type(distanceThreshold) == "number" then
		body.distance_threshold = distanceThreshold
	end
	local result, err = _request("POST", url, body)
	if err then
		log:error("clusterFaces failed: " .. err)
		return nil, err
	end
	return result
end

---
-- Get list of all persons (face clusters) with name, face_count, photo_count (no thumbnails).
-- @return table|nil { status, persons = { { person_id, name, face_count, photo_count }, ... } } or nil, err
function SearchIndexAPI.getPersons()
	local url = SearchIndexAPI.url("FACES_PERSONS")
	local result, err = _request("GET", url)
	if err then
		log:error("getPersons failed: " .. err)
		return nil, err
	end
	return result
end

---
-- Get base64 JPEG thumbnail for one person (lazy load). GET /faces/persons/<id>/thumbnail
-- @return table|nil { status, person_id, thumbnail } or nil, err
function SearchIndexAPI.getPersonThumbnail(personId)
	if not personId or personId == "" then
		return nil, "person_id required"
	end
	local url = SearchIndexAPI.url("FACES_PERSON_PHOTOS", personId, "thumbnail")
	local result, err = _request("GET", url)
	if err then
		log:error("getPersonThumbnail failed: " .. err)
		return nil, err
	end
	return result
end

---
-- Set display name for a person.
--
-- Naming also confirms the person: the backend pins every one of its faces so
-- the next clustering run keeps them together. It reports how many in
-- `confirmed`, and if the name saved but the pinning did not, it says so in
-- `warnings` — hence the whole response comes back, so a caller can show them.
--
-- @param personId string e.g. "person_0"
-- @param name string Display name (empty to clear)
-- @return boolean ok
-- @return table|string responseOrError { status, person_id, name, confirmed, warnings }
function SearchIndexAPI.setPersonName(personId, name)
	if not personId or personId == "" then
		return false, "person_id required"
	end
	local url = SearchIndexAPI.url("FACES_PERSON_PHOTOS", personId)
	local result, err = _request("PUT", url, { name = name or "" })
	if err then
		log:error("setPersonName failed: " .. err)
		return false, err
	end
	return true, result or {}
end

---
-- The query string asking for only some of a person's photos.
-- @param options table|nil eyes_open, smiling, looking_at_camera (booleans), best (a count)
-- @return string "" when it asks nothing, else starting with "?"
function SearchIndexAPI.personPhotosQuery(options)
	options = options or {}
	local parts = {}
	for _, key in ipairs({ "eyes_open", "smiling", "looking_at_camera" }) do
		if options[key] == true then
			parts[#parts + 1] = key .. "=true"
		end
	end
	if type(options.best) == "number" and options.best > 0 then
		parts[#parts + 1] = "sort=best"
		parts[#parts + 1] = string.format("limit=%d", options.best)
	end
	if #parts == 0 then
		return ""
	end
	return "?" .. table.concat(parts, "&")
end

---
-- Get photo UUIDs that contain this person.
-- @param personId string e.g. "person_0"
-- @param options table|nil see personPhotosQuery
-- @return table|nil { status, person_id, photo_uuids, not_judged, warnings } or nil, err
function SearchIndexAPI.getPhotosForPerson(personId, options)
	if not personId or personId == "" then
		return nil, "person_id required"
	end
	local url = SearchIndexAPI.url("FACES_PERSON_PHOTOS", personId, "photos")
		.. SearchIndexAPI.personPhotosQuery(options)
	local result, err = _request("GET", url, {})
	if err then
		log:error("getPhotosForPerson failed: " .. err)
		return nil, err
	end
	return result
end

---
-- URL of the People page the plugin opens in the browser.
-- Carries the catalog's db_path so the page's own requests bind the same
-- catalog the plugin talks to — the backend accepts it from the query string
-- exactly like it does from `_request`'s injected copy.
-- @return string
--- The address of a /v1/ui/ page, with the catalog's db_path and the access
--- token the page needs.
local function uiPageUrl(key)
	local url = SearchIndexAPI.url(key)
	if SearchIndexAPI.isLocalBackend() then
		local dbPath = getDbPath()
		if dbPath then
			url = url .. "?db_path=" .. _urlEncode(dbPath)
		end
	end
	-- The page sends the access token with its own requests. In the
	-- fragment, which the browser never sends anywhere: not to the backend's
	-- log, not in a Referer.
	local token = SearchIndexAPI.backendToken()
	if token then
		url = url .. "#token=" .. _urlEncode(token)
	end
	return url
end

function SearchIndexAPI.getPeopleUiUrl()
	return uiPageUrl("UI_PEOPLE")
end

function SearchIndexAPI.getSearchUiUrl()
	return uiPageUrl("UI_SEARCH")
end

---
-- Hands the search page what only Lightroom knows: the catalog, the current
-- view and selection as photo IDs, the last search options. The page reads
-- it back from the backend; a refresh posts it again.
-- @param context table `{ catalog_id, scopes = { view = { label, photo_ids }, selection = { photo_ids } }, defaults, history }`
-- @return table|nil `{ revision }`, or nil, err
function SearchIndexAPI.setSearchUiContext(context)
	local result, err = _request("POST", SearchIndexAPI.url("UI_SEARCH_CONTEXT"), context, 60)
	if err then
		log:error("setSearchUiContext failed: " .. tostring(err))
	end
	return result, err
end

--- This catalog's ID as the backend scopes its data by it, or nil.
function SearchIndexAPI.catalogIdForRequests()
	return getCatalogId()
end

---
-- Take everything a /v1/ui/ page queued for the plugin. Draining is destructive:
-- each action is handed out exactly once, so the caller must act on what it
-- gets back rather than polling again for it.
-- @param page string|nil "people" (the default) or "search": each page has
--   its own queue, so two tasks never take each other's actions.
-- @return table|nil { status, actions = { ... }, page_open } or nil, err
function SearchIndexAPI.takeUiActions(page)
	local url = SearchIndexAPI.url("UI_ACTIONS")
	if page then
		url = url .. "?page=" .. _urlEncode(page)
	end
	local result, err = _request("GET", url, nil, 10)
	if err then
		log:error("takeUiActions failed: " .. err)
		return nil, err
	end
	return result
end

---
-- Opens an agent chat. Needs the agent token — the same one AI apps use for
-- /mcp — and the local model to chat with. Returns { session_id, token, page },
-- where `page` is the path to open, carrying the chat's own token in its
-- fragment; or nil, err when the backend refused (its message says why, e.g.
-- that the agent bridge is off).
-- @param agentToken string
-- @param body table { provider, model, llm_n_ctx?, llm_n_parallel?, llm_gpu_layers? }
function SearchIndexAPI.openChatSession(agentToken, body)
	local result, err = _request(
		"POST",
		SearchIndexAPI.url("CHAT_SESSIONS"),
		body,
		30,
		{ headers = { { field = "Authorization", value = "Bearer " .. (agentToken or "") } } }
	)
	if err then
		log:error("openChatSession failed: " .. tostring(err))
	end
	return result, err
end

--- A path the backend returned (such as a chat page), as a full URL.
function SearchIndexAPI.pageUrl(path)
	return getBaseUrl() .. path
end

---
-- Agent bridge: the calls AgentBridge.lua makes. Each returns the decoded
-- answer, or nil, err, status, errorBody — the bridge re-registers when the
-- backend no longer knows its session (status 401, errorBody.reregister).
local function agentHeaders(token)
	return { { field = "X-LrGenius-Bridge-Token", value = token or "" } }
end

function SearchIndexAPI.agentRegister(body)
	return _request("POST", SearchIndexAPI.url("AGENT_BRIDGE"), body, 10, { quiet = true })
end

function SearchIndexAPI.agentUnregister(token)
	return _request(
		"DELETE",
		SearchIndexAPI.url("AGENT_BRIDGE"),
		{},
		5,
		{ headers = agentHeaders(token), quiet = true }
	)
end

function SearchIndexAPI.getAgentBridgeStatus()
	return _request("GET", SearchIndexAPI.url("AGENT_BRIDGE"), nil, 5, { quiet = true })
end

function SearchIndexAPI.agentClaimCommands(token)
	return _request(
		"GET",
		SearchIndexAPI.url("AGENT_COMMANDS"),
		nil,
		10,
		{ headers = agentHeaders(token), quiet = true }
	)
end

function SearchIndexAPI.agentPostResult(token, commandId, reply)
	return _request(
		"POST",
		SearchIndexAPI.url("AGENT_COMMANDS", commandId, "result"),
		reply,
		30,
		{ headers = agentHeaders(token) }
	)
end

function SearchIndexAPI.agentPostProgress(token, commandId, progress)
	return _request(
		"POST",
		SearchIndexAPI.url("AGENT_COMMANDS", commandId, "progress"),
		progress,
		10,
		{ headers = agentHeaders(token), quiet = true }
	)
end

---
-- Detect all faces in an image (base64). Returns list of { thumbnail, index } for selection.
-- @param imageBase64 string Base64-encoded image
-- @return table|nil { status, faces = [ { thumbnail, index }, ... ] } or nil, err
function SearchIndexAPI.detectFacesInImage(imageBase64)
	if not imageBase64 or imageBase64 == "" then
		return nil, "image (base64) required"
	end
	local url = SearchIndexAPI.url("FACES_DETECT")
	local result, err = _request("POST", url, { image = imageBase64 })
	if err then
		log:error("detectFacesInImage failed: " .. err)
		return nil, err
	end
	return result
end

---
-- Find indexed faces similar to the selected face in the image.
-- @param imageBase64 string Base64-encoded image
-- @param faceIndex number 0-based index of the face to use (default 0)
-- @param nResults number Max results (default 500 for full cluster)
-- @return table|nil { status, results = [ { face_id, photo_uuid, thumbnail, person_id, distance }, ... ] } or nil, err
function SearchIndexAPI.queryFacesByImage(imageBase64, faceIndex, nResults)
	if not imageBase64 or imageBase64 == "" then
		return nil, "image (base64) required"
	end
	local url = SearchIndexAPI.url("FACES_QUERY")
	local body = { image = imageBase64 }
	if faceIndex ~= nil and type(faceIndex) == "number" then
		body.face_index = faceIndex
	end
	if nResults ~= nil and type(nResults) == "number" then
		body.n_results = nResults
	end
	local result, err = _request("POST", url, body)
	if err then
		log:error("queryFacesByImage failed: " .. err)
		return nil, err
	end
	return result
end

function SearchIndexAPI.saveThumbnail(uuid, faceIndex, base64Data)
	local tempDir = LrPathUtils.getStandardFilePath("temp")
	local tempFile = LrPathUtils.child(tempDir, uuid .. "_" .. faceIndex .. ".jpg")
	local f = io.open(tempFile, "wb")
	if f then
		f:write(LrStringUtils.decodeBase64(base64Data))
		f:close()
		log:trace("Saved face thumbnail to: " .. tempFile)
		return tempFile
	end
	return nil
end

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
	local result, err = _request("POST", SearchIndexAPI.url("MODELS"), body, 30)
	if err then
		log:error("getModels failed: " .. tostring(err))
	end
	return result, err
end

---
-- Downloads a raw log file from the server directly to a local path on disk.
-- Bypasses JSON parsing to avoid memory exhaustion for large logs.
-- @param logType string 'backend', 'ollama', or 'lmstudio'
-- @param targetPath string local file path to save to
-- @return boolean success
function SearchIndexAPI.downloadRawLog(logType, targetPath)
	if not logType or not targetPath then
		return false
	end

	local url = SearchIndexAPI.url("LOGS_RAW", logType, "raw")
	log:trace("Downloading raw " .. logType .. " log from: " .. url)

	local ok, res, hdrs = LrTasks.pcall(function()
		return LrHttp.get(url, withAuthHeader(), 60)
	end)

	-- Status can be in hdrs.status (table) or hdrs itself (number) depending on LR version
	local status = (type(hdrs) == "table" and hdrs.status) or (type(hdrs) == "number" and hdrs) or nil

	if ok and status == 200 and res then
		local f, err = io.open(targetPath, "wb")
		if f then
			f:write(res)
			f:close()
			log:trace("Successfully downloaded and saved raw log to: " .. targetPath)
			return true
		else
			log:error("Failed to open target path for writing: " .. tostring(err))
		end
	else
		log:error(
			"Failed to download raw log: status="
				.. tostring(status)
				.. " ok="
				.. tostring(ok)
				.. " hdrsType="
				.. type(hdrs)
		)
	end
	return false
end

function SearchIndexAPI.startClipDownload()
	if not (prefs and prefs.useClip) then
		return
	end

	if SearchIndexAPI.isClipReady() then
		log:trace("CLIP model is already cached")
		return
	end

	local status, err = _request("GET", SearchIndexAPI.url("STATUS_CLIP_DOWNLOAD"))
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

	local _, postErr = _request("POST", url, body)

	if postErr then
		log:error("startClipDownload failed: " .. postErr)
		return nil, postErr
	end

	LrTasks.startAsyncTask(function()
		while true do
			local loopStatus, loopErr = _request("GET", SearchIndexAPI.url("STATUS_CLIP_DOWNLOAD"))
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
	local res, err = _request("GET", SearchIndexAPI.url("ASSETS_STATUS"))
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
	local response, err = _request("GET", SearchIndexAPI.url("FACE_RECOGNIZER"))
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
	local response, err = _request("POST", SearchIndexAPI.url("FACE_RECOGNIZER"), { recognizer = recognizer })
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
	local _, postErr = _request("POST", SearchIndexAPI.url("FACE_RECOGNIZER_DOWNLOADS"), {})
	if postErr then
		return false, postErr
	end
	local progressScope = LrProgressScope({ title = "Downloading AuraFace" })
	while true do
		local status, err = _request("GET", SearchIndexAPI.url("FACE_RECOGNIZER_DOWNLOADS"))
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

	local running, runErr = _request("GET", SearchIndexAPI.url("STATUS_ASSETS_DOWNLOAD"))
	if not runErr and running ~= nil and running.status == "downloading" then
		log:trace("Combined model download is already in progress")
		return
	end

	local progressScope = LrProgressScope({
		title = LOC("$$$/LrGeniusAI/AssetDownload/ProgressTitle=Downloading AI models"),
		functionContext = nil,
	})

	local _, postErr = _request("POST", SearchIndexAPI.url("START_ASSETS_DOWNLOAD"), {})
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
			local loopStatus, loopErr = _request("GET", SearchIndexAPI.url("STATUS_ASSETS_DOWNLOAD"))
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
	local res, err = _request("GET", url)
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
	local params = { name = _urlEncode(name) }
	if type(rank) == "string" and rank ~= "" and rank ~= "none" then
		params.rank = _urlEncode(rank)
	end
	if type(lang) == "string" and lang ~= "" then
		params.lang = _urlEncode(lang)
	end
	local url = buildUrlWithParams(SearchIndexAPI.url("SPECIES_LINKS"), params)
	local res, err = _request("GET", url, nil, 20)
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

	local status, err = _request("GET", SearchIndexAPI.url("STATUS_BIOCLIP_DOWNLOAD"))
	if not err and status ~= nil and status.status == "downloading" then
		log:trace("BioCLIP model download is already in progress")
		return
	end

	local progressScope = LrProgressScope({
		title = LOC("$$$/LrGeniusAI/BioclipDownload/ProgressTitle=Downloading AI model for species identification"),
		functionContext = nil,
	})

	local _, postErr = _request("POST", SearchIndexAPI.url("START_BIOCLIP_DOWNLOAD"), {})
	if postErr then
		log:error("startBioclipDownload failed: " .. postErr)
		progressScope:done()
		return nil, postErr
	end

	LrTasks.startAsyncTask(function()
		while true do
			local loopStatus, loopErr = _request("GET", SearchIndexAPI.url("STATUS_BIOCLIP_DOWNLOAD"))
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
	local res, err = _request("GET", SearchIndexAPI.url("LLM_CATALOG"))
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
	local res, err = _request("GET", SearchIndexAPI.url("LLM_STATUS"))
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
	local res, err = _request("POST", SearchIndexAPI.url("CHECK_LLM_DOWNLOAD"), { repo = repo, engine = engine }, 60)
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

	local status = _request("GET", SearchIndexAPI.url("STATUS_LLM_DOWNLOAD"))
	if status ~= nil and status.status == "downloading" then
		-- Only one model downloads at a time. This used to report success and
		-- drop the request, so the user waited for a model that never came.
		return false, "Another model download is still running. Wait for it to finish, then start this one."
	end

	-- A model from Hugging Face is checked again before the download starts,
	-- which takes a few requests; give it the same time as checkLlmRepo.
	local _, postErr = _request("POST", SearchIndexAPI.url("START_LLM_DOWNLOAD"), body, 60)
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
			local loopStatus, loopErr = _request("GET", SearchIndexAPI.url("STATUS_LLM_DOWNLOAD"))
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
	local res, err = _request("GET", url)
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

---
-- Checks the health of the backend server's local models (CLIP, face
-- detection) and surfaces critical loading failures to the user.
--
-- LLM provider availability (Gemini/ChatGPT/Ollama/LM Studio) is not covered
-- here: the backend has no stored API keys or base URLs to probe on a bare
-- `/health` GET, so it never reports provider status -- see
-- SearchIndexAPI.getDetailedHealth() / Util.checkPluginHealth(), which check
-- providers from the plugin side instead (stored keys + a direct ping) and
-- back the Plugin Manager's "System Health" panel and the Setup Wizard.
--
function SearchIndexAPI.checkServerHealth()
	local url = SearchIndexAPI.url("HEALTH")
	local res, err = _request("GET", url)
	if err then
		log:warn("checkServerHealth failed (could not reach /health): " .. tostring(err))
		return false, err
	end

	if res then
		-- 1. Check the SigLIP2 towers. They load independently, so which one
		-- failed decides which message is true: search and keyword lookup
		-- embed the query with the text tower, indexing embeds photos with the
		-- image tower. A server older than these two fields reports the pair
		-- in `clip_model` alone, and is still handled below — reporting the
		-- pair twice would be worse than not naming the tower.
		local hasPerTower = (res.clip_image_model ~= nil) or (res.clip_text_model ~= nil)
		if not hasPerTower then
			if res.clip_model == "failed" then
				ErrorHandler.handleError(
					LOC("$$$/LrGeniusAI/Health/ClipFailed=AI search model failed to load."),
					res.clip_error or "Unknown error loading CLIP model."
				)
			end
		else
			if res.clip_text_model == "failed" then
				ErrorHandler.handleError(
					LOC("$$$/LrGeniusAI/Health/ClipFailed=AI search model failed to load."),
					res.clip_text_error or "Unknown error loading the search model."
				)
			end
			if res.clip_image_model == "failed" then
				ErrorHandler.handleError(
					"AI image analysis model failed to load.",
					res.clip_image_error
						or "Unknown error loading the model that embeds photos. Analysis and search will not find anything until it loads."
				)
			end
		end

		-- 2. Check Face model
		if res.face_model == "failed" then
			log:warn("Face detection model failed to load on server: " .. tostring(res.face_error))
		end
	end

	return true
end

function SearchIndexAPI.diagnoseStartupFailure()
	local results = {
		binaryMissing = false,
		portBusy = false,
		logSnippet = nil,
	}

	-- 1. Check binary existence
	local serverDir = LrPathUtils.child(LrPathUtils.parent(_PLUGIN.path), "lrgenius-server")
	local serverBinary = LrPathUtils.child(serverDir, "lrgenius-server")
	if WIN_ENV then
		local serverLauncherCmd = serverBinary .. ".cmd"
		local serverExe = serverBinary .. ".exe"
		if LrFileUtils.exists(serverLauncherCmd) then
			serverBinary = serverLauncherCmd
		else
			serverBinary = serverExe
		end
	end

	if not LrFileUtils.exists(serverBinary) then
		results.binaryMissing = true
		return results
	end

	-- 2. Check port 19819 (Mac only for now)
	if MAC_ENV then
		local status, output = LrTasks.pcall(function()
			return LrTasks.execute('bash -c "lsof -i :19819 | grep LISTEN"')
		end)
		if status and output and output ~= "" then
			results.portBusy = true
		end
	end

	-- 3. Check logs for errors
	local logPath = LrPathUtils.child(getServerControlDir(), "lrgenius-server.log")
	if LrFileUtils.exists(logPath) then
		local f = io.open(logPath, "r")
		if f then
			local content = f:read("*all")
			f:close()
			local lines = {}
			for line in content:gmatch("[^\r\n]+") do
				table.insert(lines, line)
			end
			local start = math.max(1, #lines - 10)
			local snippet = {}
			for i = start, #lines do
				table.insert(snippet, lines[i])
			end
			results.logSnippet = table.concat(snippet, "\n")
		end
	end

	return results
end

function SearchIndexAPI.getDetailedHealth()
	local health = {
		backend = SearchIndexAPI.pingServer() == true,
		clip = SearchIndexAPI.isClipReady() == true,
		gemini = Secrets.has("geminiApiKey"),
		chatgpt = Secrets.has("chatgptApiKey"),
		anthropic = Secrets.has("anthropicApiKey"),
		ollama = false,
		lmstudio = false,
		-- The Other AI server counts once an address is set. It is not asked
		-- here: this runs every few seconds while the settings are open, and a
		-- remote server must not be polled for that. Whether it answers is
		-- shown in the settings' own status line and in the task dialogs.
		server = not Util.nilOrEmpty(prefs.aiServerUrl),
		-- The engine built into the backend — MLX on macOS, llama.cpp on
		-- Windows. Counted as a configured provider like any other: it is the
		-- default way to run this plug-in, and leaving it out told every user
		-- who had only downloaded a local model that they had no provider at
		-- all.
		localEngine = false,
	}

	-- `/models` reports both built-in engines, and Ollama and LM Studio as
	-- found at their default address — each empty when there is nothing to
	-- use, which is exactly the distinction this needs. No API keys are passed:
	-- a health check must not depend on a cloud round-trip.
	if health.backend then
		local modelsResp = SearchIndexAPI.getModels({ skipServer = true })
		local models = modelsResp and modelsResp.models
		if type(models) == "table" then
			local function offers(provider)
				local list = models[provider]
				return type(list) == "table" and #list > 0
			end
			health.localEngine = offers("mlx") or offers("llamacpp")
			health.ollama = offers("ollama")
			health.lmstudio = offers("lmstudio")
		end
	end

	return health
end

---
-- True when at least one LLM provider is usable: a cloud API key, a reachable
-- local app (Ollama / LM Studio), an Other AI server, or the engine built into
-- the backend (MLX on macOS, llama.cpp on Windows).
--
-- This lives here, next to the health table it reads, because two callers used
-- to spell the same condition out by hand and drifted apart: the Plug-in
-- Manager panel learned about `localEngine` and the preflight in
-- `Util.checkPluginHealth` did not. Local-model-only users were told they had
-- no provider at all and every task refused to start (issue #313). Both
-- callers now go through this one function.
--
-- @param health table  A table as returned by SearchIndexAPI.getDetailedHealth().
-- @return boolean
---
function SearchIndexAPI.hasAnyLlmProvider(health)
	if type(health) ~= "table" then
		return false
	end
	return health.localEngine == true
		or health.gemini == true
		or health.chatgpt == true
		or health.anthropic == true
		or health.ollama == true
		or health.lmstudio == true
		or health.server == true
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
	local response, err = _requestMultipart(url, mimeChunks, 120)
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
	local response, err = _request("GET", url)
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
	local response, err = _request("GET", url)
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
	local response, err = _request("DELETE", url)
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
	local response, err = _request("DELETE", url)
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
	local response, err = _request("GET", url)
	if not response then
		log:error("getTrainingStats failed: " .. tostring(err))
		return nil, err or "Unknown error"
	end
	return response, nil
end

---
-- Generate a style-matched edit recipe using the LLM-free style engine.
-- Falls back to LLM if use_llm_fallback=true and confidence is low.
-- @param photoId   string  Stable photo ID.
-- @param filepath  string  Path to an exported JPEG preview.
-- @param options   table   Same options as generateEditRecipe; extra keys:
--                           use_llm_fallback (bool), focal_length (number),
--                           capture_time (number unix), camera_make, camera_model,
--                           iso, aperture, shutter_speed.
-- @return boolean success, table|string response or error message
---
function SearchIndexAPI.getRemoteLogs()
	local url = SearchIndexAPI.url("LOGS")
	log:trace("Fetching remote logs from: " .. url)
	local response, err = _request("GET", url, nil, 10)
	log:trace("getRemoteLogs: _request returned type=" .. type(response))
	if not response then
		log:error("Failed to fetch remote logs: " .. tostring(err))
		return nil, err
	end
	return response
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

	local styleCatalogId = getCatalogId()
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
	local response, err = _requestMultipart(url, mimeChunks, 180)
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
-- Which indexed photos have no preview for the browser search page.
-- @param photoIds table|nil Only these photo ids (the selection); nil asks for
--   every indexed photo of this catalog.
-- @return table|nil { photo_ids = {...}, indexed = n, missing = n }, string|nil error
---
function SearchIndexAPI.getPhotosMissingThumbnails(photoIds)
	local body = { catalog_id = getCatalogId() }
	if photoIds ~= nil then
		body.photo_ids = photoIds
	end
	local response, err = _request("POST", SearchIndexAPI.url("THUMBNAILS_MISSING"), body, 300)
	if not response then
		return nil, err or "Unknown error"
	end
	if type(response.photo_ids) ~= "table" then
		return nil, response.error or "Unexpected response"
	end
	return response, nil
end

---
-- Stores the search-page preview of an indexed photo from a rendered image.
-- The backend scales it to its own preview size, so any JPEG will do.
-- @param photoId string
-- @param filepath string A JPEG on disk.
-- @return boolean success, string|nil error The backend's own words; a photo
--   that is not indexed is refused with a message that says so.
---
function SearchIndexAPI.uploadPhotoThumbnail(photoId, filepath)
	if not photoId or photoId == "" then
		return false, "No photo ID provided"
	end
	if not filepath or not LrFileUtils.exists(filepath) then
		return false, "No rendered image to upload"
	end
	local mimeChunks = {
		{ name = "photo_id", value = photoId },
		{
			name = "image",
			fileName = LrPathUtils.leafName(filepath),
			filePath = filepath,
			contentType = "image/jpeg",
		},
	}
	local response, err = _requestMultipart(SearchIndexAPI.url("THUMBNAIL"), mimeChunks, 60)
	if not response then
		return false, err or "Unknown error"
	end
	if response.status == "success" then
		return true, nil
	end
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
	local response, err = _requestMultipart(url, mimeChunks, 60)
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
	local catalogId = getCatalogId()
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
	local response, err = _requestMultipart(SearchIndexAPI.url("EDIT_SESSIONS"), mimeChunks, 900)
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
	local response, err = _requestMultipart(url, mimeChunks, 900)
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
	local response, err = _request("DELETE", SearchIndexAPI.url("EDIT_SESSIONS", sessionId), nil, 30)
	if not response then
		return false, err or "Unknown error"
	end
	return response.status == "success", response.error
end

--- Sends the update manifest and plugin path to the backend to perform a code-only update.
--- @param manifest table
--- @return boolean success, string|table responseOrError
function SearchIndexAPI.applyUpdate(manifest)
	local url = SearchIndexAPI.url("UPDATE_APPLY")
	local body = {
		manifest = manifest,
		plugin_path = _PLUGIN.path,
	}

	log:info("APISearchIndex: Requesting backend to apply code update...")
	local response, err = _request("POST", url, body, 300) -- Long timeout for many files
	if not response then
		return false, err or "Unknown error"
	end
	if response.status == "success" then
		return true, response
	else
		return false, response.error or "Update failed"
	end
end
return SearchIndexAPI
