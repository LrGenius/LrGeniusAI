-- Helper functions
--
-- Util is one table built by several files. This one holds what any file may
-- need: strings, tables, error texts, warnings and logs. The areas are in
-- Util<Area>.lua (UtilPhotos, UtilKeywords, UtilCulling, ...), which add their
-- functions to the table; Init.lua loads them right after this file.

Util = {}

-- Utility function to check if table contains a value
function Util.table_contains(tbl, x)
	for _, v in pairs(tbl) do
		if v == x then
			return true
		end
	end
	return false
end

-- Utility function to dump tables as JSON scrambling the API key and removing base64 strings.
local function dumpHelper(val, indent, seen)
	indent = indent or ""
	seen = seen or {}
	local val_type = type(val)

	if val_type == "string" then
		return '"' .. tostring(val):gsub('"', '\\"') .. '"'
	elseif val_type == "number" or val_type == "boolean" or val_type == "nil" then
		return tostring(val)
	elseif val_type == "table" then
		if seen[val] then
			return "{ ...cycle... }"
		end
		seen[val] = true

		if next(val) == nil then
			return "{}"
		end -- Handle empty table

		local parts = {}
		local is_array = true
		local i = 1
		for k in pairs(val) do
			if k ~= i then
				is_array = false
				break
			end
			i = i + 1
		end

		local next_indent = indent .. "  "
		if is_array then
			for _, v in ipairs(val) do
				table.insert(parts, next_indent .. dumpHelper(v, next_indent, seen))
			end
			return "{\n" .. table.concat(parts, ",\n") .. "\n" .. indent .. "}"
		else -- It's a dictionary-like table
			local sorted_keys = {}
			for k in pairs(val) do
				table.insert(sorted_keys, k)
			end
			-- Sort keys, converting to string for comparison to handle mixed key types (numbers and strings)
			table.sort(sorted_keys, function(a, b)
				return tostring(a) < tostring(b)
			end)

			for _, k in ipairs(sorted_keys) do
				local v = val[k]
				local key_str = (type(k) == "string" and not k:match("^[A-Za-z_][A-Za-z0-9_]*$"))
						and ('["' .. k .. '"]')
					or tostring(k)
				table.insert(parts, next_indent .. key_str .. " = " .. dumpHelper(v, next_indent, seen))
			end
			return "{\n" .. table.concat(parts, ",\n") .. "\n" .. indent .. "}"
		end
	else
		return tostring(val)
	end
end

function Util.dumpTable(t)
	local s = dumpHelper(t)
	-- Redact base64 data for security
	local result = s:gsub('(data = )"([A-Za-z0-9+/=]+)"', '%1"base64 removed"')
	result = result:gsub('(url = "data:image/jpeg;base64,)([A-Za-z0-9+/]+=?=?)"', '%1base64 removed"')
	-- Redact every API key field by name — prefs (chatgptApiKey, geminiApiKey,
	-- aiServerApiKey) and request bodies (api_key, openai_apikey,
	-- server_apikey) alike — so a new key field is covered without a new line.
	result = result:gsub('([%w_]*[Aa][Pp][Ii]_?[Kk][Ee][Yy]%s*=%s*)"([^"]*)"', '%1"<redacted>"')
	return result
end

local function trim(s)
	return s:match("^%s*(.-)%s*$")
end

function Util.trim(s)
	return trim(s)
end

function Util.nilOrEmpty(val)
	if type(val) == "string" then
		return val == nil or trim(val) == ""
	else
		return val == nil
	end
end

---
-- The text to show the user for an error value, or `fallback` when the value
-- carries no text at all.
--
-- Callers used to write `err or "Something failed"`, which looks like it
-- guarantees a message but does not: the empty string is truthy in Lua, so a
-- backend answering `"error": ""` sailed straight through every one of those
-- guards and produced a dialog with a blank line where the reason belongs.
-- Anything that is not a non-blank string resolves to the fallback instead;
-- a table would otherwise reach the user as "table: 0x7f...".
--
-- @param value any        The error value, from a response or a pcall.
-- @param fallback string  Optional; what to say when `value` says nothing.
-- @return string
---
function Util.errorText(value, fallback)
	fallback = fallback or "No further details were reported."
	if type(value) == "number" then
		return tostring(value)
	end
	if type(value) ~= "string" or Util.nilOrEmpty(value) then
		return fallback
	end
	return value
end

---
-- Rewrites the API wrapper's transport/HTTP errors into something a user can
-- act on. The raw text is logged where the request was made, so this only
-- changes what a dialog shows; anything unrecognised passes through untouched.
--
-- @param value any  The error value, usually from a response or a pcall.
-- @return string
---
function Util.userFacingError(value)
	if type(value) ~= "string" or value == "" then
		return value
	end
	local status, backend = value:match("^API request failed%. HTTP status: (.-)%s*%-%s*(.+)$")
	if status then
		return "The server reported an error (HTTP " .. status .. "): " .. backend
	end
	local statusOnly = value:match("^API request failed%. HTTP status: (.+)$")
	if statusOnly then
		return "The server reported an error (HTTP " .. statusOnly .. "). Check the logfile for details."
	end
	if value:match("^API request failed %(no response%)") then
		return "The LrGeniusAI server could not be reached. Check that it is running, then try again."
	end
	if value:match("^JSON decode failed") then
		return "The server returned a response that could not be read. Check the logfile for details."
	end
	return value
end

---
-- Runs `fn` inside a private catalog write gate of its own, and says whether it ran.
--
-- The gate always gets Defaults.catalogWriteAccessOptions: without a timeout,
-- Lightroom throws "blocked by another write access call" as soon as any other
-- task (its own or a plug-in's) holds write access. With one, it waits that
-- long and then returns "aborted" without running `fn` — which is why the
-- status is checked rather than assumed.
--
-- `catalog.hasPrivateWriteAccess`/`hasWriteAccess` are not consulted: they are
-- catalog-wide, true while *any* task holds a gate, so they cannot tell a
-- caller that it is itself inside one (#506). A caller that is passes
-- `insideWriteAccess`, and `fn` then runs in its gate.
-- @param catalog LrCatalog
-- @param fn function the writes
-- @param insideWriteAccess boolean|nil the caller already holds a write gate
-- @return boolean true when `fn` ran to the end
-- @return string|nil why not
--
function Util.privateCatalogWrite(catalog, fn, insideWriteAccess)
	local ran = false
	local ok, statusOrErr = LrTasks.pcall(function()
		if insideWriteAccess then
			fn()
			ran = true
			return "executed"
		end
		return catalog:withPrivateWriteAccessDo(function()
			fn()
			ran = true
		end, Defaults.catalogWriteAccessOptions)
	end)
	if not ok then
		return false, tostring(statusOrErr)
	end
	if not ran then
		return false,
			string.format(
				"write access was not granted within %s s (%s); another task may be writing to the catalog",
				tostring(Defaults.catalogWriteAccessOptions.timeout),
				tostring(statusOrErr or "not run")
			)
	end
	return true, nil
end

---
-- Returns a stable unique identifier for the given catalog, for cross-catalog backend tracking.
-- Stored in catalog plugin properties; generated once (MD5 of path + timestamp) and reused.
-- @param catalog LrCatalog|nil Optional; defaults to LrApplication.activeCatalog().
-- @return string catalog_id (e.g. "cat_" .. 32 hex chars), or nil, error on failure.
--
function Util.getCatalogIdentifier(catalog)
	catalog = catalog or LrApplication.activeCatalog()
	if not catalog then
		return nil, "No catalog"
	end
	local existing = catalog:getPropertyForPlugin(_PLUGIN, "catalogIdentifier")
	if not Util.nilOrEmpty(existing) then
		return existing, nil
	end
	local path = catalog:getPath() or ""
	local seed = path .. tostring(LrDate.currentTime())
	local digest = LrMD5.digest(seed)
	if Util.nilOrEmpty(digest) then
		return nil, "Could not generate catalog identifier"
	end
	local catalogId = "cat_" .. digest
	local saved, saveErr = Util.privateCatalogWrite(catalog, function()
		-- Another task may have generated one while this one waited for the gate.
		local current = catalog:getPropertyForPlugin(_PLUGIN, "catalogIdentifier")
		if Util.nilOrEmpty(current) then
			catalog:setPropertyForPlugin(_PLUGIN, "catalogIdentifier", catalogId)
		else
			catalogId = current
		end
	end)
	-- An ID that is not stored would be a different one next time, and the
	-- backend data recorded under it would belong to no catalog.
	if not saved then
		return nil, "Could not save the catalog identifier: " .. tostring(saveErr)
	end
	return catalogId, nil
end

---
-- Puts text on the system clipboard. The SDK has no clipboard of its own, so
-- this goes through a temporary file and the system's own tool: pbcopy on
-- macOS, clip on Windows. The file is deleted straight away — it may hold a
-- secret (the agent setup carries its token).
-- @param text string
-- @return boolean true when the text is on the clipboard
-- @return string|nil why not
--
function Util.copyToClipboard(text)
	local name = "lrgenius-clipboard-" .. tostring(math.floor(LrDate.currentTime() * 1000)) .. ".txt"
	local path = LrPathUtils.child(LrPathUtils.getStandardFilePath("temp"), name)
	local fh = io.open(path, "wb")
	if not fh then
		return false, "a temporary file could not be written"
	end
	fh:write(tostring(text or ""))
	fh:close()
	local command = WIN_ENV and ('cmd /c clip < "' .. path .. '"') or ('/usr/bin/pbcopy < "' .. path .. '"')
	local status = LrTasks.execute(command)
	LrFileUtils.delete(path)
	if status ~= 0 then
		return false, "the system clipboard tool failed (exit " .. tostring(status) .. ")"
	end
	return true
end

function Util.string_split(s, delimiter)
	local t = {}
	for str in string.gmatch(s, "([^" .. delimiter .. "]+)") do
		table.insert(t, trim(str))
	end
	return t
end

-- How many earlier inputs an editable drop-down offers when no length is given.
local DEFAULT_HISTORY_LENGTH = 15

---
-- Puts `entry` at the top of a most-recent-first input history.
--
-- Backs the editable drop-downs (search term, top-level keyword, style label):
-- what was used last is offered first next time. Blank entries are not
-- recorded, and an earlier copy of the same entry -- compared without regard
-- to case or surrounding space -- moves up instead of appearing twice, in the
-- spelling used most recently.
--
-- Returns a new table rather than editing `history`. LrPrefs saves a table
-- when it is assigned, not when its contents change, so a `table.insert` into
-- the stored one would be gone the next time Lightroom starts.
--
-- @param history table|nil The stored list, most recent first.
-- @param entry string|nil What was just used.
-- @param maxEntries number|nil How many to keep; 15 when omitted.
-- @return table The new list, to assign back to prefs.
--
function Util.pushHistory(history, entry, maxEntries)
	local limit = tonumber(maxEntries) or DEFAULT_HISTORY_LENGTH
	local result = {}
	local seen = {}
	local function add(value)
		if #result >= limit or type(value) ~= "string" then
			return
		end
		local trimmed = Util.trim(value)
		local key = string.lower(trimmed)
		if trimmed == "" or seen[key] then
			return
		end
		seen[key] = true
		table.insert(result, trimmed)
	end

	add(entry)
	if type(history) == "table" then
		for _, value in ipairs(history) do
			add(value)
		end
	end
	return result
end

---
-- The items for an editable drop-down: the history first, then any of
-- `extras` it does not already hold.
--
-- `extras` covers the values worth offering before anything has been typed --
-- the top-level keywords LrGeniusAI already knows about, say. Duplicates and
-- blanks are dropped the same way Util.pushHistory drops them, and anything
-- that is not a string is skipped, so a damaged prefs entry yields a shorter
-- list rather than a dialog that fails to open.
--
-- @param history table|nil Most recent first, as Util.pushHistory keeps it.
-- @param extras table|nil Further values, offered after the history.
-- @return table Array of strings, for a combo_box's `items`.
--
function Util.historyItems(history, extras)
	local items = Util.pushHistory(history, nil, math.huge)
	local seen = {}
	for _, value in ipairs(items) do
		seen[string.lower(value)] = true
	end
	if type(extras) == "table" then
		for _, value in ipairs(extras) do
			if type(value) == "string" then
				local trimmed = Util.trim(value)
				local key = string.lower(trimmed)
				if trimmed ~= "" and not seen[key] then
					seen[key] = true
					table.insert(items, trimmed)
				end
			end
		end
	end
	return items
end

function Util.getStringsFromRelativePath(absolutePath)
	local catalog = LrApplication.activeCatalog()
	local rootFolders = catalog:getFolders()

	for _, folder in ipairs(rootFolders) do
		local rootFolder = folder:getPath()
		local relativePath = LrPathUtils.parent(LrPathUtils.makeRelative(absolutePath, rootFolder))
		if
			relativePath ~= nil
			and string.len(relativePath) > 0
			and string.len(relativePath) < string.len(absolutePath)
		then
			relativePath = string.gsub(relativePath, "[/\\\\]", " ")
			relativePath = string.gsub(relativePath, "[^%a%säöüÄÖÜ]", "")
			relativePath = string.gsub(relativePath, "[^%w%s]", "")
			return relativePath
		end
	end
end

function Util.getLogfilePath()
	local filename = "LrGeniusAI.log"
	local macPath14 = LrPathUtils.getStandardFilePath("home") .. "/Library/Logs/Adobe/Lightroom/LrClassicLogs/"
	local winPath14 = LrPathUtils.getStandardFilePath("home")
		.. "\\AppData\\Local\\Adobe\\Lightroom\\Logs\\LrClassicLogs\\"
	local macPathOld = LrPathUtils.getStandardFilePath("documents") .. "/LrClassicLogs/"
	local winPathOld = LrPathUtils.getStandardFilePath("documents") .. "\\LrClassicLogs\\"

	local lightroomVersion = LrApplication.versionTable()

	if lightroomVersion.major >= 14 then
		if MAC_ENV then
			return macPath14 .. filename
		else
			return winPath14 .. filename
		end
	else
		if MAC_ENV then
			return macPathOld .. filename
		else
			return winPathOld .. filename
		end
	end
end

---
-- Formats a timestamp into a filesystem-safe string (YYYY-MM-DD_HH-MM-SS).
-- @param timestamp number Unix timestamp (defaults to current time).
-- @return string Formatted timestamp.
--
function Util.formatTimestampSafe(timestamp)
	timestamp = timestamp or LrDate.currentTime()
	local w3c = LrDate.timeToW3CDate(timestamp)
	-- Convert W3C format (YYYY-MM-DDTHH:MM:SSZ) to filesystem safe (YYYY-MM-DD_HH-MM-SS)
	return w3c:gsub("T", "_"):gsub(":", "-"):sub(1, 19)
end

---
-- Formats a duration as "m:ss" (or "h:mm:ss" past an hour) for progress
-- captions. A ticking clock is what distinguishes a slow operation from a
-- frozen one, so this is used wherever a task can run for minutes.
-- @param seconds number Duration in seconds; nil/negative/NaN are treated as 0.
-- @return string Formatted duration.
--
function Util.formatElapsedTime(seconds)
	local total = tonumber(seconds) or 0
	-- NaN compares false against itself; catch it before math.floor.
	if total ~= total or total < 0 then
		total = 0
	end
	total = math.floor(total)
	local hours = math.floor(total / 3600)
	local minutes = math.floor((total % 3600) / 60)
	local secs = total % 60
	if hours > 0 then
		return string.format("%d:%02d:%02d", hours, minutes, secs)
	end
	return string.format("%d:%02d", minutes, secs)
end

---
-- What every question about a problem starts with: versions, system, which
-- backend, whether the log is detailed. Opens the log of each Lightroom start
-- and goes into the report folder.
-- @param separator string
-- @return string
--
function Util.environmentLines(separator)
	local url = tostring(prefs.backendServerUrl or "")
	return table.concat({
		"Plug-in: "
			.. string.format("%s.%s.%s", tostring(Info.MAJOR), tostring(Info.MINOR), tostring(Info.REVISION))
			.. " (build "
			.. tostring(Info.BUILD)
			.. ")",
		"Lightroom: " .. tostring(LrApplication.versionString()),
		"System: " .. (MAC_ENV and "macOS " or "Windows ") .. tostring(LrSystemInfo.osVersion()),
		-- Without a user name and password someone put into the address.
		"Service: " .. (url:gsub("//[^/@]*@", "//")),
		"Detailed log: " .. (log:isDetailed() and "on" or "off"),
	}, separator)
end

function Util.copyLogfilesToDesktop(extraInfo)
	local progressScope = LrProgressScope({
		title = LOC("$$$/LrGeniusAI/PluginInfo/CopyingLogs=Copying log files to Desktop..."),
		canCancel = true,
	})

	local folderName = "LrGenius_" .. Util.formatTimestampSafe(LrDate.currentTime())
	local folder = LrPathUtils.child(LrPathUtils.getStandardFilePath("desktop"), folderName)
	if LrFileUtils.exists(folder) then
		LrFileUtils.moveToTrash(folder)
	end

	if progressScope:isCanceled() then
		progressScope:done()
		return
	end
	progressScope:setPortionComplete(0.1, 1)

	LrFileUtils.createDirectory(folder)

	extraInfo = extraInfo or {}
	local reportPath = LrPathUtils.child(folder, "report.txt")
	local report = io.open(reportPath, "w")
	if report then
		report:write("LrGeniusAI Error Report\n")
		report:write("======================\n\n")
		report:write("Date: " .. Util.formatTimestampSafe(LrDate.currentTime()) .. "\n")
		if extraInfo.error then
			report:write("Error: " .. tostring(extraInfo.error) .. "\n")
		end
		if extraInfo.details then
			report:write("Details: " .. tostring(extraInfo.details) .. "\n")
		end
		report:write("\n" .. Util.environmentLines("\n") .. "\n")
		report:close()
	end

	if progressScope:isCanceled() then
		progressScope:done()
		return
	end
	progressScope:setPortionComplete(0.3, 1)

	local filePath = LrPathUtils.child(folder, "LrGeniusAI.log")
	local logFilePath = Util.getLogfilePath()
	if LrFileUtils.exists(logFilePath) then
		-- On Windows, LrFileUtils.copy can fail if the file is locked by the logger.
		-- Reading the file content via LrFileUtils.readFile is more robust.
		local content = LrFileUtils.readFile(logFilePath)
		if content then
			local f = io.open(filePath, "wb")
			if f then
				f:write(content)
				f:close()
			else
				-- Fallback to copy if file handle fails
				LrFileUtils.copy(logFilePath, filePath)
			end
		else
			-- Fallback to copy if read fails
			LrFileUtils.copy(logFilePath, filePath)
		end
	else
		log:warn("Logfile not found: " .. tostring(logFilePath))
		-- Don't show error here, just continue as we might have server logs
	end

	if progressScope:isCanceled() then
		progressScope:done()
		return
	end
	progressScope:setPortionComplete(0.5, 1)
	progressScope:setCaption(LOC("$$$/LrGeniusAI/Util/FetchingServerLogs=Fetching server-side logs via API..."))

	-- Use the new streaming method to download logs directly to disk, avoiding memory spikes
	local url = tostring(prefs.backendServerUrl or "")
	local host = (url:match("://([^:/]+)") or url:match("^([^:/]+)") or ""):lower()
	local prefix = ""
	if host ~= "" and host ~= "127.0.0.1" and host ~= "localhost" then
		prefix = host .. "-"
	end

	local logFiles = {
		{ type = "backend", filename = "lrgenius-server.log" },
		{ type = "ollama", filename = "ollama.log" },
		{ type = "lmstudio", filename = "lmstudio.log" },
	}

	local missingBackendLog = false
	for i, logInfo in ipairs(logFiles) do
		if progressScope:isCanceled() then
			break
		end

		local targetName = prefix .. logInfo.filename
		local targetPath = LrPathUtils.child(folder, targetName)

		progressScope:setCaption(LOC("$$$/LrGeniusAI/Util/FetchingLog=Fetching ^1...", logInfo.filename))
		local success = SearchIndexAPI.downloadRawLog(logInfo.type, targetPath)

		if not success and logInfo.type == "backend" then
			missingBackendLog = true
		end

		progressScope:setPortionComplete(0.5 + (i / #logFiles) * 0.4, 1)
	end

	progressScope:setPortionComplete(1.0, 1)
	progressScope:setCaption(LOC("$$$/LrGeniusAI/common/Done=Done."))
	progressScope:done()

	if LrFileUtils.exists(folder) then
		LrShell.revealInShell(folder)
		if missingBackendLog then
			LrDialogs.message(
				"The log of the LrGeniusAI service is missing",
				"The service could not be reached and its log file was not found, so the folder holds only the "
					.. "plug-in's own log.",
				"warning"
			)
		end
	else
		ErrorHandler.handleError(LOC("$$$/LrGeniusAI/Util/LogfileCopyFailed=Logfile copy failed"), folder)
	end
end

---
-- What a Tag & Describe run does with photos that already have AI data, in one
-- line for its first dialog: the settings behind it are in Advanced options.
--
-- @param options table { saveDataToCatalog, regenerateMetadata }
-- @return string
--
function Util.savingHint(options)
	if options.saveDataToCatalog == false then
		return "The results stay in LrGeniusAI's index; no texts are written to Lightroom (see Advanced options)."
	end
	if options.regenerateMetadata then
		return "Everything is created again, also for photos that already have AI data (see Advanced options)."
	end
	return "Photos that already have AI data keep it; only what is missing is added."
end

---
-- Runs one of the plug-in's Task*.lua files the way its menu item would, for
-- tasks that have a button instead. Read each time, like Lightroom does, since
-- `require` runs a file only once.
--
-- @param name string The file name, e.g. "TaskExportCullFixture.lua".
--
function Util.runTaskFile(name)
	local path = LrPathUtils.child(_PLUGIN.path, name)
	local ok, err = LrTasks.pcall(function()
		local chunk, compileError = loadstring(LrFileUtils.readFile(path), "@" .. path)
		if not chunk then
			error(compileError)
		end
		chunk()
	end)
	if not ok then
		ErrorHandler.handleError("Could not start " .. name, tostring(err))
	end
end

function Util.deepcopy(o, seen)
	seen = seen or {}
	if o == nil then
		return nil
	end
	if seen[o] then
		return seen[o]
	end

	local no
	if type(o) == "table" then
		no = {}
		seen[o] = no

		for k, v in next, o, nil do
			no[Util.deepcopy(k, seen)] = Util.deepcopy(v, seen)
		end
		setmetatable(no, Util.deepcopy(getmetatable(o), seen))
	else
		no = o
	end
	return no
end

---
-- Adds a value to a list kept in the preferences, in a way that gets saved.
--
-- LrPrefs saves a preference when its key is assigned, and the SDK warns it
-- may not notice a change made inside a table already stored under a key. So
-- `table.insert(prefs.someList, x)` changes the list for this session only,
-- and the addition is gone once Lightroom restarts. The list is copied,
-- extended and assigned back instead. The copy also leaves alone the table the
-- preference was seeded with: `knownTopLevelKeywords` starts out as
-- `Defaults.defaultTopLevelKeywords` itself, not a copy of it.
--
-- @param store table The preferences (`prefs`), or a table standing in for them.
-- @param key string The preference holding the list.
-- @param value any The value to add; nil adds nothing.
-- @return boolean Whether the value was added; false when it was already there.
--
function Util.appendToPrefsList(store, key, value)
	if value == nil then
		return false
	end
	local current = store[key]
	if type(current) ~= "table" then
		current = {}
	end
	if Util.table_contains(current, value) then
		return false
	end
	local updated = Util.deepcopy(current)
	table.insert(updated, value)
	store[key] = updated
	return true
end

---
-- Splits a string into a table based on a delimiter.
-- @param str The string to split.
-- @param delimiter The delimiter string.
-- @return table of parts
--
function Util.split(str, delimiter)
	local result = {}
	local from = 1
	local delim_from, delim_to = string.find(str, delimiter, from, true)
	while delim_from do
		table.insert(result, string.sub(str, from, delim_from - 1))
		from = delim_to + 1
		delim_from, delim_to = string.find(str, delimiter, from, true)
	end
	table.insert(result, string.sub(str, from))
	return result
end

---
-- The warnings a backend response carries, as a list of strings.
--
-- Current backends send a `warnings` array. Older ones sent a single
-- `warning` string with several reports joined by newlines; that is split
-- back apart so each report is counted on its own. Repeats are dropped.
--
-- @param response table|nil A decoded backend response.
-- @return table Array of non-empty strings (possibly empty).
--
function Util.responseWarnings(response)
	local result, seen = {}, {}
	if type(response) ~= "table" then
		return result
	end
	local function add(text)
		if text == nil then
			return
		end
		text = tostring(text):gsub("^%s+", ""):gsub("%s+$", "")
		if text ~= "" and not seen[text] then
			seen[text] = true
			table.insert(result, text)
		end
	end
	if type(response.warnings) == "table" then
		for _, text in ipairs(response.warnings) do
			add(text)
		end
		return result
	end
	if type(response.warning) == "string" then
		for line in response.warning:gmatch("[^\r\n]+") do
			add(line)
		end
	end
	return result
end

---
-- A per-run collection of warnings, deduplicated by text.
--
-- One cause usually hits many photos in a batch ("white balance was not
-- transferred" for every JPEG); listing it once per photo buries every other
-- report. The tally keeps each text once, with how many photos it hit and the
-- first of them, so the end-of-run dialog can say "(12 photos)".
--
-- @return table An empty tally for Util.tallyWarnings/Util.formatWarningTally.
--
function Util.newWarningTally()
	return { order = {}, entries = {} }
end

---
-- Records one photo's warnings in a tally. Each photo counts once per text,
-- however often the text is reported for it — within one list, or across
-- several calls for the same photo (the backend's warnings, then the ones
-- from applying the edit).
--
-- @param tally table From Util.newWarningTally.
-- @param warnings table|nil Array of warning strings for this photo.
-- @param photoName string|nil The photo's file name, shown when only one
--        photo is affected.
-- @param photoKey any|nil What identifies the photo within the run; defaults
--        to `photoName`. Pass something unique when names can repeat (the
--        same file name in two folders). With neither, every call counts.
--
function Util.tallyWarnings(tally, warnings, photoName, photoKey)
	if type(tally) ~= "table" or type(warnings) ~= "table" then
		return
	end
	if photoKey == nil then
		photoKey = photoName
	end
	local seenInCall = {}
	for _, warning in ipairs(warnings) do
		local text = warning ~= nil and tostring(warning) or ""
		if text ~= "" and not seenInCall[text] then
			seenInCall[text] = true
			local entry = tally.entries[text]
			if not entry then
				table.insert(tally.order, text)
				entry = { text = text, count = 0, firstPhoto = photoName, photos = {}, seq = #tally.order }
				tally.entries[text] = entry
			end
			if photoKey == nil then
				entry.count = entry.count + 1
			elseif not entry.photos[photoKey] then
				entry.photos[photoKey] = true
				entry.count = entry.count + 1
			end
		end
	end
end

---
-- Number of distinct warnings in a tally.
--
function Util.warningTallySize(tally)
	if type(tally) ~= "table" or type(tally.order) ~= "table" then
		return 0
	end
	return #tally.order
end

---
-- The tally as dialog lines: the `maxShown` distinct warnings that hit the
-- most photos, most frequent first, then in the order they first appeared;
-- each with the photo count (or the one photo's name), followed by a line
-- counting the rest. A run-wide cause is never the one folded away, and
-- nothing is dropped silently.
--
-- @param tally table From Util.newWarningTally.
-- @param maxShown number|nil How many distinct warnings to list (default 5).
-- @return table Array of lines, e.g. "- White balance ... (12 photos)".
--
function Util.formatWarningTally(tally, maxShown)
	local lines = {}
	local total = Util.warningTallySize(tally)
	if total == 0 then
		return lines
	end
	maxShown = tonumber(maxShown) or 5
	if maxShown < 1 then
		maxShown = 1
	end
	local ranked = {}
	for i, text in ipairs(tally.order) do
		local entry = tally.entries[text]
		entry.seq = entry.seq or i
		ranked[i] = entry
	end
	-- table.sort is not stable, so the first-seen index breaks ties explicitly.
	table.sort(ranked, function(a, b)
		if a.count ~= b.count then
			return a.count > b.count
		end
		return a.seq < b.seq
	end)
	for i = 1, math.min(maxShown, total) do
		local entry = ranked[i]
		local suffix
		if entry.count > 1 then
			suffix = " (" .. tostring(entry.count) .. " photos)"
		elseif entry.firstPhoto and entry.firstPhoto ~= "" then
			suffix = " (" .. tostring(entry.firstPhoto) .. ")"
		else
			suffix = ""
		end
		table.insert(lines, "- " .. entry.text .. suffix)
	end
	local hidden = total - maxShown
	if hidden > 0 then
		table.insert(
			lines,
			"... and " .. tostring(hidden) .. " more " .. (hidden == 1 and "warning" or "warnings") .. " (see the log)"
		)
	end
	return lines
end

---
-- Joins warnings for one dialog: the first `maxShown`, then a count of the
-- rest. A wall of lines is as unreadable as none, and dropping the rest
-- silently would hide problems.
--
-- @param list table List of strings.
-- @param maxShown number|nil Defaults to 5.
-- @return string|nil nil when the list is empty.
--
function Util.formatWarningList(list, maxShown)
	if type(list) ~= "table" or #list == 0 then
		return nil
	end
	maxShown = maxShown or 5
	local shown = {}
	for i = 1, math.min(maxShown, #list) do
		table.insert(shown, list[i])
	end
	local text = table.concat(shown, "\n\n")
	if #list > #shown then
		text = text .. "\n\n... and " .. tostring(#list - #shown) .. " more warnings"
	end
	return text
end

return Util
