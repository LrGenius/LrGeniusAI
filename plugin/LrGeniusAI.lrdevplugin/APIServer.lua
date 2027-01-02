-- The backend process: starting and stopping it, its version, health, logs,
-- statistics, backup and update.
-- Part of SearchIndexAPI; the request code it uses is in APISearchIndex.lua.

function SearchIndexAPI.getStats()
	local cid = SearchIndexAPI.catalogIdForRequests()
	local url = SearchIndexAPI.url("STATS")
	if cid then
		url = url .. (url:find("?") and "&" or "?") .. "catalog_id=" .. cid
	end
	return SearchIndexAPI._request("GET", url)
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

function SearchIndexAPI.checkVersionCompatibility()
	local pluginVersion = tostring(Info.MAJOR) .. "." .. tostring(Info.MINOR) .. "." .. tostring(Info.REVISION)
	local pluginReleaseTag = "v" .. pluginVersion
	local body = {
		plugin_version = pluginVersion,
		plugin_release_tag = pluginReleaseTag,
		plugin_build = tonumber(Info.BUILD) or 0,
	}
	return SearchIndexAPI._request("POST", SearchIndexAPI.url("VERSION_CHECK"), body)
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

function SearchIndexAPI.downloadDatabaseBackup()
	local url = SearchIndexAPI.url("DB_BACKUP")
	local outputPath = LrDialogs.runSavePanel({
		title = "Save database backup",
		prompt = "Save Backup",
		canCreateDirectories = true,
		requiredFileType = "zip",
	})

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
	local responseBody, hdrs = SearchIndexAPI._request("POST", url, {}, nil, { raw = true })
	if responseBody == nil then
		local err = hdrs or "Backup download failed"
		return false, err
	end
	local status = (type(hdrs) == "number") and hdrs or (type(hdrs) == "table" and hdrs.status) or nil
	if status == nil or status < 200 or status >= 300 then
		local err = "Backup download failed. HTTP status: " .. tostring(status or "unknown")
		if type(responseBody) == "string" and #responseBody > 0 then
			local ok, decoded = LrTasks.pcall(function()
				return JSON:decode(responseBody)
			end)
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
	if type(dataToWrite) ~= "string" then
		log:warn(
			"downloadDatabaseBackup: responseBody is not a string, converting via tostring. type="
				.. tostring(type(dataToWrite))
		)
		dataToWrite = tostring(dataToWrite)
	end

	-- Both report a full disk by returning nil and a reason, not by raising. A
	-- backup cut short must not be called saved.
	local writeOk, writeErr = file:write(dataToWrite)
	local closeOk, closeErr = file:close()
	if not writeOk or not closeOk then
		writeErr = writeErr or closeErr
		LrFileUtils.delete(outputPath)
		local err = "Could not write backup file: " .. tostring(writeErr)
		log:error("downloadDatabaseBackup: " .. err)
		return false, err
	end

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

local function getServerPidFilePath()
	return LrPathUtils.child(SearchIndexAPI._getServerControlDir(), SERVER_PID_FILENAME)
end

local function getServerOkFilePath()
	return LrPathUtils.child(SearchIndexAPI._getServerControlDir(), SERVER_OK_FILENAME)
end

local function getServerLockFilePath()
	return LrPathUtils.child(SearchIndexAPI._getServerControlDir(), SERVER_LOCK_FILENAME)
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

-- Whether the backend runs under this process id. The name is checked too: a
-- pid file outlives a crash, and the system gives its number to another program,
-- which killServer must not end.
local function isPidAlive(pid)
	if not pid then
		return false
	end
	if MAC_ENV then
		-- Exit code 0 => process exists and is the backend
		local cmd = "ps -p " .. tostring(pid) .. " -o comm= 2>/dev/null | grep -qi genius"
		local rc = LrTasks.execute(cmd)
		return rc == 0
	end
	if WIN_ENV then
		-- Best-effort (avoid brittle parsing of tasklist output)
		local cmd = 'tasklist /FI "PID eq ' .. tostring(pid) .. '" | findstr /I "genius" >NUL'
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
	log:info("Requesting graceful backend shutdown")

	-- /shutdown returns JSON, so we can go through _request() decoding.
	LrTasks.pcall(function()
		SearchIndexAPI._request("POST", url, {}, shutdownRequestTimeoutSeconds)
	end)

	local deadline = LrDate.currentTime() + graceSeconds
	while LrDate.currentTime() < deadline do
		if not SearchIndexAPI.pingServer() then
			cleanupServerPidAndOkFiles()
			return true
		end
		LrTasks.sleep(pollIntervalSeconds)
	end

	log:warn("Graceful shutdown timed out; escalating to kill")
	return SearchIndexAPI.killServer({ killMode = "force", forceWaitSeconds = opts.forceWaitSeconds or 10 })
end

function SearchIndexAPI.unloadResources()
	local url = SearchIndexAPI.url("UNLOAD")
	local status, response = LrTasks.pcall(function()
		return SearchIndexAPI._request("POST", url, {}, 10) -- 10s timeout
	end)
	if status and response then
		log:info("Backend models unloaded successfully")
		return true
	else
		log:warn("Failed to unload backend models: " .. tostring(response))
		return false
	end
end

function SearchIndexAPI.restartBackend()
	local url = SearchIndexAPI.url("RESTART")
	log:info("Requesting backend restart via API")
	local _, err = SearchIndexAPI._request("POST", url, {}, 5)
	if err then
		return false, err
	end

	-- Wait a bit and then ping until back
	LrTasks.sleep(2)
	local deadline = LrDate.currentTime() + 60
	while LrDate.currentTime() < deadline do
		if SearchIndexAPI.pingServer() then
			log:info("Backend restarted successfully")
			local dbPath = SearchIndexAPI._getDbPath()
			local initialized, initErr = SearchIndexAPI.initializeCatalog(dbPath)
			if not initialized then
				return false, initErr
			end
			return true
		end
		LrTasks.sleep(1)
	end
	return false, "Restart timeout"
end

---
-- Turns the backend's detailed (debug) log on or off.
-- @return boolean ok, string|nil error
function SearchIndexAPI.setBackendDetailedLog(on)
	local result, err = SearchIndexAPI._request("PUT", SearchIndexAPI.url("LOG_LEVEL"), { debug = on == true }, 5)
	if not result then
		return false, err
	end
	return true, nil
end

-- The backend forgets the switch when it restarts, so it is told again at each
-- connect. Only ever switched on here: another computer may be using the same
-- backend with it on. A failure stays in the log (`_request` writes it): the
-- detailed log is a help for tracking down a problem, not a result anyone
-- waits for, and ticking the box does report one.
local function resendDetailedLog()
	if log:isDetailed() then
		SearchIndexAPI.setBackendDetailedLog(true)
	end
end

function SearchIndexAPI.initializeCatalog(dbPath)
	if not SearchIndexAPI.isLocalBackend() then
		resendDetailedLog()
		return true
	end

	if not dbPath then
		dbPath = SearchIndexAPI._getDbPath()
	end

	local url = SearchIndexAPI.url("INITIALIZE")
	-- Long, because the first start after an update may convert the database,
	-- which takes minutes on a large catalog.
	local response, err = SearchIndexAPI._request("POST", url, { db_path = dbPath }, 600)

	if response and (response.status == "success" or response.status == "already_initialized") then
		log:info("Backend is ready with the database " .. tostring(dbPath))
		resendDetailedLog()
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

	log:warn("Forcing backend process kill: " .. tostring(killCmd))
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
		local dbPath = SearchIndexAPI._getDbPath()
		local initialized, initErr = SearchIndexAPI.initializeCatalog(dbPath)
		if initialized then
			return true
		end
		return false, initErr
	end

	if not SearchIndexAPI.isLocalBackend() then
		log:trace("Backend URL points to remote server, skipping local server start")
		return false
	end

	if not acquireStartLock(lockStaleSeconds) then
		log:trace("Backend start lock is active; another start attempt may be in progress")
		return false
	end

	local dbPath = SearchIndexAPI._getDbPath()

	-- Why the start failed, for the caller to show.
	local startError = nil

	-- Make sure we don't leave the lock behind on early returns.
	local ok, startResult = LrTasks.pcall(function()
		-- If pid/OK are stale, clean them before starting.
		local pid = readPidFromPidFile()
		if pid and not isPidAlive(pid) then
			cleanupServerPidAndOkFiles()
		end

		local serverBinary = SearchIndexAPI._serverBinaryPath()
		if not LrFileUtils.exists(serverBinary) then
			log:error(tostring(serverBinary) .. " not found. Not trying to start server")
			startError = "The backend is not installed. Run the LrGeniusAI installer again."
			return false
		end

		local startServerCmd
		if WIN_ENV then
			startServerCmd = SearchIndexAPI._windowsStartCommand(serverBinary, dbPath)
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

		log:info("Trying to start search index server with command: " .. tostring(startServerCmd))
		LrTasks.startAsyncTask(function()
			local result = LrTasks.execute(startServerCmd)
			if result == 0 then
				log:trace("The command that starts the backend finished")
			else
				log:warn("The command that starts the backend ended with exit code " .. tostring(result))
			end
		end)

		local deadline = LrDate.currentTime() + readyTimeoutSeconds
		while LrDate.currentTime() < deadline do
			if SearchIndexAPI.pingServer() then
				log:info("Search index server is running")
				-- Initialize with current catalog
				local initialized, initErr = SearchIndexAPI.initializeCatalog(dbPath)
				if initialized then
					SearchIndexAPI.checkServerHealth()
					return true
				end
				startError = initErr
			end
			LrTasks.sleep(0.5)
		end

		-- Diagnose failure
		startError = startError or "The backend did not answer within " .. tostring(readyTimeoutSeconds) .. " seconds."
		local diag = SearchIndexAPI.diagnoseStartupFailure()
		if diag.binaryMissing then
			log:error(
				LOC(
					"$$$/LrGeniusAI/Diagnostics/BinaryMissing=The backend server binary is missing from the plugin folder."
				)
			)
		elseif diag.portBusy then
			startError = "Port 19819 is already in use by another application."
		end
		log:error("The backend did not start: " .. tostring(startError))
		if diag.logSnippet then
			log:error(LOC("$$$/LrGeniusAI/Diagnostics/LogSnippet=Recent server errors:") .. "\n" .. diag.logSnippet)
		end
		return false
	end)

	releaseStartLock()

	if not ok then
		log:error("startServer: unexpected error: " .. tostring(startResult))
		return false, tostring(startResult)
	end

	if startResult == true then
		return true
	end
	return false, startError
end

--- Where the backend is installed: the system location of the PKG/EXE
--- installer, or else next to the plugin (development, old installs). The file
--- need not exist.
function SearchIndexAPI._serverBinaryPath()
	local installed = nil
	if MAC_ENV then
		installed = "/Applications/LrGeniusAI/Server/lrgenius-server"
	elseif WIN_ENV then
		installed = "C:\\Program Files\\LrGeniusAI\\backend\\lrgenius-server.exe"
	end
	if installed and LrFileUtils.exists(installed) then
		return installed
	end
	local serverDir = LrPathUtils.child(LrPathUtils.parent(_PLUGIN.path), "lrgenius-server")
	local bundled = LrPathUtils.child(serverDir, "lrgenius-server")
	if WIN_ENV then
		local launcher = bundled .. ".cmd"
		return LrFileUtils.exists(launcher) and launcher or bundled .. ".exe"
	end
	return bundled
end

--- The command that starts the backend on Windows without a console window:
--- through the installer's run_hidden.vbs, which passes its arguments on, or
--- with `start /b` where that is not there.
function SearchIndexAPI._windowsStartCommand(serverBinary, dbPath)
	local serverDir = LrPathUtils.parent(serverBinary)
	local wrapper = LrPathUtils.child(serverDir, "run_hidden.vbs")
	local arguments = '"' .. serverBinary .. '" --db-path "' .. dbPath .. '"'
	if serverBinary:match("%.exe$") and LrFileUtils.exists(wrapper) then
		return 'wscript.exe "' .. wrapper .. '" ' .. arguments
	end
	return 'start /b /d "' .. serverDir .. '" "" ' .. arguments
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
	local res, err = SearchIndexAPI._request("GET", url)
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
	if not LrFileUtils.exists(SearchIndexAPI._serverBinaryPath()) then
		results.binaryMissing = true
		return results
	end

	-- 2. Check port 19819 (Mac only for now)
	if MAC_ENV then
		-- The exit code: 0 when grep found a listener.
		local status, exitCode = LrTasks.pcall(function()
			return LrTasks.execute('bash -c "lsof -i :19819 | grep -q LISTEN"')
		end)
		if status and exitCode == 0 then
			results.portBusy = true
		end
	end

	-- 3. Check logs for errors
	local logPath = LrPathUtils.child(SearchIndexAPI._getServerControlDir(), "lrgenius-server.log")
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

	local ok, res, hdrs = LrTasks.pcall(function()
		return LrHttp.get(url, SearchIndexAPI._withAuthHeader(), 60)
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
		local reason = "HTTP status " .. tostring(status) .. (ok and "" or (", " .. tostring(res)))
		if logType ~= "backend" and status == 404 then
			-- Ollama or LM Studio is not on the backend's computer.
			log:trace("There is no " .. logType .. " log to fetch")
		else
			log:error("The " .. logType .. " log could not be fetched: " .. reason)
			-- A backend that is gone is a likely reason to collect logs. Its own
			-- then still lies next to its database, on this computer.
			if logType == "backend" and SearchIndexAPI.isLocalBackend() then
				local onDisk = LrPathUtils.child(LrPathUtils.parent(SearchIndexAPI._getDbPath()), "lrgenius-server.log")
				if LrFileUtils.exists(onDisk) then
					LrFileUtils.copy(onDisk, targetPath)
					return not not LrFileUtils.exists(targetPath)
				end
			end
		end
	end
	return false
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
	local response, err = SearchIndexAPI._request("GET", url, nil, 10)
	if not response then
		return nil, err
	end
	return response
end

--- Has the backend install a release: it downloads the plugin and its own new
--- binary, replaces both and restarts. Answers once that is done.
--- @param manifest table
--- @return boolean success, table|string responseOrError, table|nil errorBody
---   errorBody.installer_required is set (with release_url) when only the full
---   installer can install this release.
function SearchIndexAPI.applyUpdate(manifest)
	local url = SearchIndexAPI.url("UPDATE_APPLY")
	local body = {
		manifest = manifest,
		plugin_path = _PLUGIN.path,
	}

	log:info("APISearchIndex: Requesting backend to install the update...")
	-- Longer than the backend's own limits for its two downloads, plus the
	-- time a user may take to answer the administrator prompt.
	local response, err, _, errorBody = SearchIndexAPI._request("POST", url, body, 3600)
	if not response then
		return false, err or "Unknown error", errorBody
	end
	if response.status == "success" then
		return true, response
	end
	return false, response.error or "Update failed", response
end
