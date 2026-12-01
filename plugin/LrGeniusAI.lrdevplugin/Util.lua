-- Helper functions

Util = {}

local DEFAULT_PARTIAL_HASH_WINDOW_BYTES = 4 * 1024 * 1024
local STABLE_ID_ALGO = "stable_meta_v1"
local LEGACY_HASH_ALGO = "md5_partial"
-- A virtual copy's ID: its master's ID, then VIRTUAL_COPY_ID_MARKER and the
-- copy's own Lightroom UUID. Copies used to share their master's ID, so every
-- copy and the master were one entry in the index (see getGlobalPhotoIdForPhoto).
local VIRTUAL_COPY_ALGO = "virtual_copy_v1"
local VIRTUAL_COPY_ID_MARKER = ":vc:"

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
	catalog:withPrivateWriteAccessDo(function()
		catalog:setPropertyForPlugin(_PLUGIN, "catalogIdentifier", catalogId)
	end)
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

function Util.encodePhotoToBase64(filePath)
	local file = io.open(filePath, "rb")
	if not file then
		return nil
	end

	local data = file:read("*all")
	file:close()

	local base64 = LrStringUtils.encodeBase64(data)
	return base64
end

function Util.getDefaultPartialHashWindowBytes()
	return DEFAULT_PARTIAL_HASH_WINDOW_BYTES
end

local function safeGetRawMetadata(photo, key)
	local ok, value = LrTasks.pcall(function()
		return photo:getRawMetadata(key)
	end)
	if ok then
		return value
	end
	return nil
end

local function safeGetFormattedMetadata(photo, key)
	local ok, value = LrTasks.pcall(function()
		return photo:getFormattedMetadata(key)
	end)
	if ok then
		return value
	end
	return nil
end

---
-- Whether a photo is a raw capture, as Lightroom sees it.
--
-- The backend cannot work this out for itself: everything it receives has been
-- normalised to JPEG first, so the original encoding is no longer in the bytes.
-- Lightroom's `fileFormat` is the authoritative answer, and this is the single
-- place that reads it, so the rest of the plug-in and the backend agree on one
-- definition rather than each guessing from a file extension.
--
-- Why it matters: raw holds a stop or more above what its default rendering
-- shows, so blown highlights are recoverable there and gone on a rendered file.
-- The edit guardrails use it to decide how far the white point may be pushed.
--
-- It is only a fallback for which white balance a photo uses (Kelvin in
-- `Temperature` for raw, an offset in `IncrementalTemperature` for rendered
-- files): a DNG converted from a JPEG counts as raw here but has the rendered
-- kind. DevelopEditManager.whiteBalanceFamily asks the develop settings first
-- and falls back to this. The three answers are kept apart: a readable non-raw
-- format is `false`, but a format we could not read at all is `nil` rather than
-- `false`, and a `nil` family means no white balance is written at all.
--
-- DNG counts as raw — that is how Lightroom treats it, and a DNG carries the
-- same headroom.
--
-- @param photo LrPhoto The photo object.
-- @return boolean|nil True for RAW and DNG, false for a known other format,
--         nil when the format could not be determined.
--
function Util.isRawPhoto(photo)
	if photo == nil then
		return nil
	end
	local format = safeGetRawMetadata(photo, "fileFormat")
	if type(format) ~= "string" or format == "" then
		return nil
	end
	format = format:upper()
	return format == "RAW" or format == "DNG"
end

---
-- Where the catalog says a photo was taken.
--
-- The backend used to read this out of the image bytes it was handed, which
-- worked only for the small exported JPEGs: normalising a raw original -- or
-- any JPEG over the server's 2048 px limit -- re-encodes it, and the JPEG that
-- comes out carries neither EXIF nor IPTC. So a run with "submit originals"
-- turned on sent no location at all, however carefully the user had set the
-- switch (issue #321). The catalog does not have that problem, and it is also
-- the only source that reflects a place corrected in Lightroom after import.
--
-- Only the confirmed fields are here. Lightroom's reverse-geocoding
-- *suggestions* (the greyed-out ones) are not reachable through the SDK and do
-- not reach the exported file or the XMP sidecar either -- the backend turns
-- the coordinates into a place name itself for exactly that case.
--
-- @param photo LrPhoto The photo object.
-- @return table Fields to merge into a photo's request options; empty when the
--         catalog knows nothing about where the photo was taken.
--
function Util.getPhotoLocation(photo)
	local location = {}
	if photo == nil then
		return location
	end

	local fields = {
		location_sublocation = "location",
		location_city = "city",
		location_state = "stateProvince",
		location_country = "country",
		location_country_code = "isoCountryCode",
	}
	for field, metadataKey in pairs(fields) do
		local value = safeGetFormattedMetadata(photo, metadataKey)
		if type(value) == "string" then
			local cleaned = trim(value)
			if cleaned ~= "" then
				location[field] = cleaned
			end
		end
	end

	-- Both halves or neither: a latitude on its own is not a position, and the
	-- backend would have nothing to look a place name up with.
	local gps = safeGetRawMetadata(photo, "gps")
	if type(gps) == "table" and type(gps.latitude) == "number" and type(gps.longitude) == "number" then
		location.gps_latitude = gps.latitude
		location.gps_longitude = gps.longitude
	end

	return location
end

---
-- Names of the people Lightroom's face recognition has tagged on a photo.
--
-- Lightroom stores a named face as an ordinary keyword whose `keywordType`
-- attribute is "person", so once keywords have been flattened to plain strings
-- a person's name is indistinguishable from a place or an object. That is the
-- bug this exists to fix: handed "Ivo" in the same breath as "beach" and
-- "sunset", a model happily writes "the rocky shore of Ivo Beach" (issue
-- #315). Reading the keyword objects is the only way to tell the two apart.
--
-- Defensive throughout: `getAttributes` is not implemented by every keyword
-- object we may be handed, and a photo whose keywords cannot be read has to
-- degrade to "no face tags known" -- which is exactly the behaviour the
-- plug-in had before this existed -- rather than fail the indexing run.
--
-- @param photo LrPhoto The photo object.
-- @return table Array of person names (and their synonyms), in catalog order,
--         deduplicated.
--
function Util.getPersonKeywordNames(photo)
	if photo == nil then
		return {}
	end
	local keywords = safeGetRawMetadata(photo, "keywords")
	if type(keywords) ~= "table" then
		return {}
	end

	local names = {}
	local seen = {}
	local function remember(value)
		if type(value) ~= "string" then
			return
		end
		local cleaned = trim(value)
		if cleaned ~= "" and not seen[cleaned:lower()] then
			seen[cleaned:lower()] = true
			table.insert(names, cleaned)
		end
	end

	for _, keyword in ipairs(keywords) do
		local ok, attributes = LrTasks.pcall(function()
			return keyword:getAttributes()
		end)
		-- Compared case-insensitively: the SDK documents the value as
		-- "person", and a keyword written by another tool is not worth losing
		-- over its capitalisation.
		local keywordType = ok and type(attributes) == "table" and attributes.keywordType or nil
		if type(keywordType) == "string" and keywordType:lower() == "person" then
			local okName, name = LrTasks.pcall(function()
				return keyword:getName()
			end)
			if okName then
				remember(name)
			end
			-- A person keyword's synonyms are more names for the same person,
			-- and Lightroom writes them into the exported keyword list beside
			-- the name itself. Left out of this list they would stay in the
			-- plain keywords and read as scenery again.
			if type(attributes.synonyms) == "table" then
				for _, synonym in ipairs(attributes.synonyms) do
					remember(synonym)
				end
			end
		end
	end
	return names
end

---
-- Adds the prompts that ship with the plugin to the user's set, once each.
--
-- "Add it if it is missing" would put a preset the user deleted back on every
-- launch; "add it only on a fresh install" would never reach the people who
-- already have the plugin, who are exactly the ones a new preset is for. So
-- what is remembered is not which prompts exist but which have already been
-- offered: seeded once, then the user's set is theirs — edits stay edited and
-- deletions stay deleted.
--
-- @param prompts table|nil Map of prompt name -> instruction (the user's set).
-- @param seeded table|nil Map of prompt name -> true, the names already offered.
-- @param builtins table Array of `{ name = ..., instruction = ... }`, in order.
-- @return table The prompts, with any newly offered built-in added.
-- @return table The record of offered names, updated.
-- @return boolean Whether anything changed and the two are worth storing.
--
function Util.seedBuiltinPrompts(prompts, seeded, builtins)
	local result = prompts or {}
	local offered = seeded or {}
	local changed = prompts == nil or seeded == nil

	for _, preset in ipairs(builtins or {}) do
		if not offered[preset.name] then
			-- Only when the name is free: a user who wrote their own "Default"
			-- keeps it, and it is still marked as offered so this never runs
			-- against that name again.
			if result[preset.name] == nil then
				result[preset.name] = preset.instruction
			end
			offered[preset.name] = true
			changed = true
		end
	end

	return result, offered, changed
end

---
-- Builds the items for a prompt-picker popup menu, in a fixed order.
--
-- Three dialogs each built this list by iterating the prompts table with
-- `pairs`, whose order Lua does not define and which changes between runs.
-- With a single prompt that was invisible; the moment a second one shipped it
-- became a menu that reorders itself behind the user's back.
--
-- @param prompts table Map of prompt name -> instruction text (may be nil).
-- @param firstName string|nil A name to pin to the top (the default prompt).
-- @return table Array of `{ title = name, value = name }`, `firstName` first
--   and the rest alphabetically, compared case-insensitively so "beach" and
--   "Beach" do not depend on the locale's idea of order.
--
function Util.promptMenuItems(prompts, firstName)
	local names = {}
	for name in pairs(prompts or {}) do
		table.insert(names, name)
	end
	table.sort(names, function(a, b)
		if firstName ~= nil then
			if a == firstName then
				return b ~= firstName
			elseif b == firstName then
				return false
			end
		end
		local la, lb = string.lower(a), string.lower(b)
		if la == lb then
			return a < b
		end
		return la < lb
	end)

	local items = {}
	for _, name in ipairs(names) do
		table.insert(items, { title = name, value = name })
	end
	return items
end

---
-- Resolves a prompt name to one that actually exists in `prompts`.
--
-- The prompt picker is a popup_menu whose items are built from the prompt
-- table and whose value is the stored name. Nothing kept the two in step: a
-- prompt could vanish from the table (deleted, or -- see Util.storePromptText
-- -- emptied in a way that dropped its key) while `prefs.prompt` still named
-- it. The menu then has no item matching its value, and what Lightroom does
-- with that is platform-dependent: it may snap the selection to another
-- prompt, which reads as "my edit was not saved", or leave the bound value
-- nil, at which point the dialog's own observer writes `prompts[nil]`, and
-- "table index is nil" raised inside a binding callback takes Lightroom down
-- with it.
--
-- @param prompts table Map of prompt name -> instruction text (may be nil).
-- @param name string|nil The stored selection.
-- @param defaultName string|nil The name to prefer when the selection is gone.
-- @return string|nil A name present in `prompts`, or nil when it holds none.
--
function Util.resolvePromptName(prompts, name, defaultName)
	if type(prompts) ~= "table" then
		return nil
	end
	if type(name) == "string" and prompts[name] ~= nil then
		return name
	end
	if type(defaultName) == "string" and prompts[defaultName] ~= nil then
		return defaultName
	end
	-- Whatever is first in menu order, so the fallback matches what the user
	-- sees at the top of the picker rather than an arbitrary hash order.
	local items = Util.promptMenuItems(prompts, defaultName)
	if items[1] then
		return items[1].value
	end
	return nil
end

---
-- Stores a prompt's text under `name`, keeping the entry alive when the text
-- is empty.
--
-- Two Lua facts meet badly in the dialogs' `selectedPrompt` observer. Writing
-- nil into a table *removes* the key, so a prompt whose text the user cleared
-- stopped existing instead of becoming empty -- the entry disappeared, the
-- menu lost it, and the edit came back on the next open. And `t[nil] = v`
-- raises "table index is nil", so the same observer firing while no prompt is
-- selected throws from inside Lightroom's UI callback.
--
-- Emptying the field is a legitimate edit -- it means "no custom persona,
-- use the backend's own" -- so it is stored as an empty string, and
-- Util.promptForRequest is what turns that into an omitted field on the wire.
--
-- @param prompts table Map of prompt name -> instruction text.
-- @param name string|nil The prompt to write to.
-- @param text string|nil The new text; nil is stored as "".
-- @return boolean True when the text was stored.
--
function Util.storePromptText(prompts, name, text)
	if type(prompts) ~= "table" or type(name) ~= "string" or name == "" then
		return false
	end
	prompts[name] = type(text) == "string" and text or ""
	return true
end

---
-- The prompt text to put on the wire, or nil when there is nothing to send.
--
-- A blank custom prompt is not an instruction to give the model an empty
-- system prompt; it means the user wants no persona of their own. Every
-- backend route already falls back to its built-in default when the field is
-- absent, so blank is sent as absent.
--
-- @param text string|nil The prompt text from the dialog.
-- @return string|nil The trimmed text, or nil when it is blank.
--
function Util.promptForRequest(text)
	if type(text) ~= "string" then
		return nil
	end
	local trimmed = Util.trim(text)
	if trimmed == "" then
		return nil
	end
	return trimmed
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

---
-- Splits a flattened keyword list into ordinary keywords and face tags.
--
-- `keywordTagsForExport` flattens person keywords and the rest of the
-- catalog's keywords into one comma-separated list, which is precisely what
-- makes a person's name readable as scenery. Matching is case-insensitive and
-- on the whole name, so a person called "Ivo" pulls "Ivo" out of the keywords
-- and leaves "Ivory Coast" alone.
--
-- Only names that actually occur in `keywords` are reported as face tags: a
-- person keyword excluded from export was never sent to the model before, and
-- this change is about labelling the context correctly, not about widening it.
--
-- @param keywords table Array of keyword strings (may be nil).
-- @param personNames table Array of person names from Util.getPersonKeywordNames (may be nil).
-- @return table Keywords with every person name removed.
-- @return table The person names found among those keywords, in catalog order.
--
function Util.partitionPersonKeywords(keywords, personNames)
	local plain = {}
	local faces = {}

	local personByLower = {}
	if type(personNames) == "table" then
		for _, name in ipairs(personNames) do
			if type(name) == "string" then
				local cleaned = trim(name)
				if cleaned ~= "" then
					personByLower[cleaned:lower()] = cleaned
				end
			end
		end
	end

	local matched = {}
	if type(keywords) == "table" then
		for _, keyword in ipairs(keywords) do
			if type(keyword) == "string" then
				local cleaned = trim(keyword)
				if cleaned ~= "" then
					local person = personByLower[cleaned:lower()]
					if person then
						matched[person] = true
					else
						table.insert(plain, cleaned)
					end
				end
			end
		end
	end

	if type(personNames) == "table" then
		for _, name in ipairs(personNames) do
			if type(name) == "string" then
				local cleaned = trim(name)
				if matched[cleaned] then
					matched[cleaned] = nil
					table.insert(faces, cleaned)
				end
			end
		end
	end

	return plain, faces
end

---
-- Extracts standardized EXIF metadata from a photo for use by the backend.
-- Handles robustness for newer RAW formats (like .CR3) where raw metadata might be elusive.
-- @param photo LrPhoto The photo object.
-- @return table Map of EXIF fields (capture_time, focal_length, camera_make, camera_model, iso, aperture, shutter_speed).
--
function Util.getPhotoExif(photo)
	local exif = {}

	-- Focal Length (raw number)
	local fl = safeGetRawMetadata(photo, "focalLength")
	if type(fl) == "number" then
		exif.focal_length = fl
	end

	-- Capture Time (Unix timestamp)
	local dt = safeGetRawMetadata(photo, "dateTime")
	if type(dt) == "number" then
		exif.capture_time = dt
	end

	-- Camera Make & Model
	-- Prefer formatted metadata for camera info as it is often more reliably populated
	-- for modern proprietary RAW formats (CR3, etc.) in the SDK.
	local make = safeGetFormattedMetadata(photo, "cameraMaker") or safeGetRawMetadata(photo, "cameraMaker")
	if type(make) == "string" and make ~= "" then
		exif.camera_make = make
	end

	local model = safeGetFormattedMetadata(photo, "cameraModel") or safeGetRawMetadata(photo, "cameraModel")
	if type(model) == "string" and model ~= "" then
		exif.camera_model = model
	end

	-- ISO
	local iso = safeGetRawMetadata(photo, "isoSpeedRating")
	if type(iso) == "number" then
		exif.iso = iso
	end

	-- Aperture
	local ap = safeGetRawMetadata(photo, "aperture")
	if type(ap) == "number" then
		exif.aperture = ap
	end

	-- Shutter Speed (formatted string e.g. "1/200")
	local ss = safeGetFormattedMetadata(photo, "shutterSpeed")
	if type(ss) == "string" and ss ~= "" then
		exif.shutter_speed = ss
	end

	-- Exposure compensation in EV. This is the only thing that lets culling
	-- tell an exposure bracket apart from a burst, and without it a bracketed
	-- sequence gets one frame nominated as the winner and the rest offered up
	-- as reject candidates. Deliberately left nil rather than defaulted to 0
	-- when the camera did not record it: the backend requires every frame in a
	-- group to carry a value, and a fabricated 0 would read as "all frames shot
	-- at the same compensation", which is how a focus stack is recognised.
	local eb = safeGetRawMetadata(photo, "exposureBias")
	if type(eb) == "number" then
		exif.exposure_bias = eb
	end

	return exif
end

function Util.computeStableMetadataPhotoId(photo)
	if not photo then
		return nil, "Photo is nil"
	end

	local fileName = safeGetFormattedMetadata(photo, "fileName") or ""
	local dateTime = safeGetRawMetadata(photo, "dateTime") or ""
	local width = safeGetRawMetadata(photo, "width") or ""
	local height = safeGetRawMetadata(photo, "height") or ""
	local fileFormat = safeGetRawMetadata(photo, "fileFormat") or ""
	local cameraModel = safeGetFormattedMetadata(photo, "cameraModel") or ""
	local lens = safeGetFormattedMetadata(photo, "lens") or ""
	local focalLength = safeGetFormattedMetadata(photo, "focalLength") or ""
	local aperture = safeGetFormattedMetadata(photo, "aperture") or ""
	local shutterSpeed = safeGetFormattedMetadata(photo, "shutterSpeed") or ""
	local isoSpeed = safeGetFormattedMetadata(photo, "isoSpeedRating") or ""

	local payload = table.concat({
		tostring(fileName),
		tostring(dateTime),
		tostring(width),
		tostring(height),
		tostring(fileFormat),
		tostring(cameraModel),
		tostring(lens),
		tostring(focalLength),
		tostring(aperture),
		tostring(shutterSpeed),
		tostring(isoSpeed),
	}, "|")

	if Util.nilOrEmpty(payload) or payload == string.rep("|", 10) then
		return nil, "Insufficient metadata for stable photo ID"
	end

	local digest = LrMD5.digest(payload)
	if Util.nilOrEmpty(digest) then
		return nil, "Stable metadata digest failed"
	end
	return "meta1:" .. digest, nil
end

local function getFileAttributes(filePath)
	if Util.nilOrEmpty(filePath) then
		return nil, "File path missing"
	end

	if not LrFileUtils.exists(filePath) then
		return nil, "File does not exist"
	end
	if not LrFileUtils.isReadable(filePath) then
		return nil, "File is not readable"
	end

	local attributes = LrFileUtils.fileAttributes(filePath) or {}
	local fileSize = tonumber(attributes.fileSize)
	if not fileSize then
		return nil, "Could not read file size"
	end

	return {
		fileSize = fileSize,
		fileModificationDate = tonumber(attributes.fileModificationDate) or 0,
	}, nil
end

function Util.computePartialFileMd5(filePath, windowBytes)
	if type(LrMD5) ~= "table" or type(LrMD5.digest) ~= "function" then
		return nil, "LrMD5.digest is unavailable"
	end

	local startedAt = LrDate.currentTime()
	local attributes, attrErr = getFileAttributes(filePath)
	if not attributes then
		log:error("computePartialFileMd5: file attribute error for " .. tostring(filePath) .. ": " .. tostring(attrErr))
		return nil, attrErr
	end

	local chunkSize = math.max(1, tonumber(windowBytes) or DEFAULT_PARTIAL_HASH_WINDOW_BYTES)
	local fh = io.open(filePath, "rb")
	if not fh then
		log:error("computePartialFileMd5: could not open file for binary read: " .. tostring(filePath))
		return nil, "Could not open file for binary read"
	end

	local firstLen = math.min(attributes.fileSize, chunkSize)
	local firstChunk = fh:read(firstLen) or ""

	local lastChunk = ""
	if attributes.fileSize > firstLen then
		local lastOffset = math.max(0, attributes.fileSize - chunkSize)
		fh:seek("set", lastOffset)
		lastChunk = fh:read(math.min(chunkSize, attributes.fileSize)) or ""
	end
	fh:close()

	local md5Input = tostring(attributes.fileSize) .. ":" .. firstChunk .. ":" .. lastChunk
	local digest = LrMD5.digest(md5Input)
	if Util.nilOrEmpty(digest) then
		log:error("computePartialFileMd5: digest failed for " .. tostring(filePath))
		return nil, "MD5 digest failed"
	end

	local elapsedMs = math.floor((LrDate.currentTime() - startedAt) * 1000)
	log:trace(
		"computePartialFileMd5: file="
			.. tostring(filePath)
			.. " size="
			.. tostring(attributes.fileSize)
			.. " chunkSize="
			.. tostring(chunkSize)
			.. " firstLen="
			.. tostring(firstLen)
			.. " lastLen="
			.. tostring(string.len(lastChunk))
			.. " elapsedMs="
			.. tostring(elapsedMs)
	)

	return digest,
		{
			fileSize = attributes.fileSize,
			fileModificationDate = attributes.fileModificationDate,
			windowBytes = chunkSize,
		}
end

function Util.buildGlobalPhotoId(filePath, windowBytes)
	local digest, metadataOrErr = Util.computePartialFileMd5(filePath, windowBytes)
	if not digest then
		return nil, metadataOrErr
	end

	if type(metadataOrErr) ~= "table" then
		return nil, "Invalid hash metadata"
	end
	local metadata = metadataOrErr
	local fileSize = tostring(metadata.fileSize or 0)
	local mtime = tostring(math.floor(tonumber(metadata.fileModificationDate) or 0))
	local globalPhotoId = "md5p:" .. fileSize .. ":" .. mtime .. ":" .. digest
	return globalPhotoId, metadata
end

-- Identity bookkeeping belongs to the catalog, never to LrPhoto metadata:
-- even private photo:setPropertyForPlugin writes advance Lightroom's lastEditTime.
-- One durable record per Lightroom UUID keeps IDs stable across renames/restarts
-- without a catalog-sized JSON blob or a process-global cache leaking across catalogs.
local PHOTO_ID_CACHE_PREFIX = "photoIdentityV1_"

local function readPhotoIdentity(catalog, key)
	local raw = catalog:getPropertyForPlugin(_PLUGIN, key)
	if raw == nil or raw == "" then
		return nil
	end
	local record = JSON:decode(raw)
	if
		type(record) ~= "table"
		or type(record.id) ~= "string"
		or Util.nilOrEmpty(record.id)
		or (
			record.algorithm ~= STABLE_ID_ALGO
			and record.algorithm ~= LEGACY_HASH_ALGO
			and record.algorithm ~= VIRTUAL_COPY_ALGO
		)
	then
		error("Invalid photo identity cache entry. Restore the catalog from a backup before retrying.")
	end
	return record
end

---
-- Backend photo ID -> photo, for every photo whose identity is already
-- cached, read without touching any file. Finding a photo *by* its ID needs
-- the ID the backend knows, which is the last one cached, even when the
-- original is offline or has changed since; checking each file (what
-- getGlobalPhotoIdForPhoto does for older hash IDs) is what made a lookup
-- across a large catalog take tens of seconds.
-- @param catalog LrCatalog
-- @param photos table LrPhoto list
-- @param onProgress function|nil called with (done, total) every few hundred photos
-- @return table id -> LrPhoto
-- @return table photos with no cached identity yet
-- @return table set of IDs cached for more than one photo (id -> true); the
--         first table holds only one of those photos
--
function Util.indexCachedPhotoIds(catalog, photos, onProgress)
	local byId, uncached, duplicates = {}, {}, {}
	local raw = catalog:batchGetRawMetadata(photos, { "uuid", "isVirtualCopy" })
	for index, photo in ipairs(photos) do
		local row = raw[photo] or {}
		local uuid = row.uuid
		local ok, record = false, nil
		if not Util.nilOrEmpty(uuid) then
			ok, record = LrTasks.pcall(readPhotoIdentity, catalog, PHOTO_ID_CACHE_PREFIX .. uuid)
		end
		-- A virtual copy cached under its master's ID (before copies had their
		-- own) counts as uncached: resolving it gives it its own ID.
		if ok and record and row.isVirtualCopy == true and record.algorithm ~= VIRTUAL_COPY_ALGO then
			record = nil
		end
		if ok and record then
			if byId[record.id] and byId[record.id] ~= photo then
				duplicates[record.id] = true
			end
			byId[record.id] = photo
		else
			uncached[#uncached + 1] = photo
		end
		if index % 500 == 0 then
			if onProgress then
				onProgress(index, #photos)
			end
			LrTasks.yield()
		end
	end
	return byId, uncached, duplicates
end

local function photoIdentityIsCurrent(record, attributes)
	if not record then
		return false
	end
	if record.algorithm == STABLE_ID_ALGO or record.algorithm == VIRTUAL_COPY_ALGO then
		return true
	end
	-- Keep the last known identity for offline photos. A scan must not lose
	-- their backend association just because the originals are disconnected.
	return record.algorithm == LEGACY_HASH_ALGO
		and (
			not attributes
			or (
				tonumber(record.fileSize) == attributes.fileSize
				and math.floor(tonumber(record.fileModificationDate) or 0)
					== math.floor(attributes.fileModificationDate)
			)
		)
end

-- Saves `record` as the photo's identity and returns its ID. Never returns a
-- newly computed ID until it is durable: otherwise a rename/restart after a
-- failed cache write could orphan backend data. `adoptCurrent(current)` says
-- whether a record another task saved meanwhile wins over `record`.
local function persistPhotoIdentity(catalog, key, record, adoptCurrent)
	local didSave = false
	local saved, saveErr = LrTasks.pcall(function()
		local function save()
			local current = readPhotoIdentity(catalog, key)
			if current and adoptCurrent(current) then
				record = current
			else
				catalog:setPropertyForPlugin(_PLUGIN, key, JSON:encode(record))
			end
			didSave = true
		end
		if catalog.hasPrivateWriteAccess or catalog.hasWriteAccess then
			save()
		else
			catalog:withPrivateWriteAccessDo(save)
		end
	end)
	if not saved or not didSave then
		return nil,
			"Could not save photo identity. Check catalog write access and retry: " .. tostring(
				saveErr or "write access was not granted"
			)
	end
	return record.id, nil
end

-- A virtual copy is its own photo for LrGeniusAI: each copy has its own crop
-- and develop settings, so its own description, keywords and search entry.
-- Its ID is the master's ID plus the copy's Lightroom UUID, which leaves every
-- master's ID as it was. Copies used to get their master's ID; `previousId`
-- keeps that shared ID for a copy that had one, so the one-time catalog
-- migration can tell the user which copies now need indexing of their own.
local function getVirtualCopyPhotoId(photo, catalog, uuid, key, record, options)
	if not options.forceRecompute and record and record.algorithm == VIRTUAL_COPY_ALGO then
		return record.id, nil
	end
	local master = photo:getRawMetadata("masterPhoto")
	if not master then
		return nil, "Lightroom did not report the original photo of this virtual copy"
	end
	local masterId, masterErr = Util.getGlobalPhotoIdForPhoto(master, { windowBytes = options.windowBytes })
	if not masterId then
		return nil, "Could not identify the original photo of this virtual copy: " .. tostring(masterErr)
	end
	local previousId
	if record and record.algorithm == VIRTUAL_COPY_ALGO then
		previousId = record.previousId
	elseif record then
		previousId = record.id
	else
		local legacyId = photo:getPropertyForPlugin(_PLUGIN, "globalPhotoId")
		if not Util.nilOrEmpty(legacyId) then
			previousId = legacyId
		end
	end
	local fresh = {
		id = masterId .. VIRTUAL_COPY_ID_MARKER .. uuid,
		algorithm = VIRTUAL_COPY_ALGO,
		previousId = previousId,
	}
	return persistPhotoIdentity(catalog, key, fresh, function(current)
		return not options.forceRecompute and current.algorithm == VIRTUAL_COPY_ALGO
	end)
end

--- Resolves a backend ID without writing any photo metadata, including on a
--- cache miss or forceRecompute. Existing photo properties are read-only legacy
--- input; new and migrated identities are stored in catalog plugin properties.
function Util.getGlobalPhotoIdForPhoto(photo, options)
	options = options or {}
	if not photo then
		return nil, "Photo is nil"
	end
	local catalog = photo.catalog or LrApplication.activeCatalog()
	local uuid = photo:getRawMetadata("uuid")
	if not catalog or Util.nilOrEmpty(uuid) then
		return nil, "A catalog and photo UUID are required to preserve the photo identity"
	end
	local key = PHOTO_ID_CACHE_PREFIX .. uuid
	local ok, record = LrTasks.pcall(readPhotoIdentity, catalog, key)
	if not ok then
		return nil, "Could not read photo identity: " .. tostring(record)
	end
	if photo:getRawMetadata("isVirtualCopy") == true then
		return getVirtualCopyPhotoId(photo, catalog, uuid, key, record, options)
	end
	local initialId = record and record.id
	-- Stable IDs need no disk access, including when the original is offline.
	if not options.forceRecompute and record and record.algorithm == STABLE_ID_ALGO then
		return record.id, nil
	end

	local originalFilePath = photo:getRawMetadata("path")
	local attributes = getFileAttributes(originalFilePath)
	if not options.forceRecompute then
		if photoIdentityIsCurrent(record, attributes) then
			return record.id, nil
		end
		-- Only consult the old photo cache when no catalog record exists. A
		-- recomputed catalog ID must never be replaced by stale photo metadata.
		if not record then
			local legacyId = photo:getPropertyForPlugin(_PLUGIN, "globalPhotoId")
			if not Util.nilOrEmpty(legacyId) then
				local legacy = {
					id = legacyId,
					algorithm = photo:getPropertyForPlugin(_PLUGIN, "globalPhotoIdAlgorithm"),
					fileSize = photo:getPropertyForPlugin(_PLUGIN, "globalPhotoIdFileSize"),
					fileModificationDate = photo:getPropertyForPlugin(_PLUGIN, "globalPhotoIdFileModificationDate"),
				}
				if photoIdentityIsCurrent(legacy, attributes) then
					record = legacy
				end
			end
		end
	end

	if options.forceRecompute or not photoIdentityIsCurrent(record, attributes) then
		local id, idErr = Util.computeStableMetadataPhotoId(photo)
		record = { id = id, algorithm = STABLE_ID_ALGO }
		if not id then
			log:trace("Stable metadata ID unavailable; using partial hash: " .. tostring(idErr))
			local fallbackId, metadataOrErr = Util.buildGlobalPhotoId(originalFilePath, options.windowBytes)
			if not fallbackId then
				return nil, metadataOrErr
			end
			if type(metadataOrErr) ~= "table" then
				return nil, "Invalid photo metadata"
			end
			record = metadataOrErr
			record.id = fallbackId
			record.algorithm = LEGACY_HASH_ALGO
		end
	end

	return persistPhotoIdentity(catalog, key, record, function(current)
		-- Another task may have resolved this photo while write access yielded.
		return not options.forceRecompute
			and current.id ~= initialId
			and current.algorithm ~= VIRTUAL_COPY_ALGO
			and photoIdentityIsCurrent(current, attributes)
	end)
end

---
-- Gives every virtual copy in the catalog its own photo ID (see
-- getVirtualCopyPhotoId) and counts the copies that until now shared their
-- original's ID. Resolving an ID migrates a copy as well, so copies already
-- resolved since the update still count: their record keeps `previousId`.
-- @param catalog LrCatalog
-- @param onProgress function|nil called with (done, total)
-- @return table { copies = n, separated = n, failures = { "file: reason", ... } }
--
function Util.migrateVirtualCopyIdentities(catalog, onProgress)
	local photos = catalog:getAllPhotos()
	local raw = catalog:batchGetRawMetadata(photos, { "uuid", "isVirtualCopy" })
	local copies = {}
	for _, photo in ipairs(photos) do
		local row = raw[photo]
		if row and row.isVirtualCopy == true and not Util.nilOrEmpty(row.uuid) then
			copies[#copies + 1] = { photo = photo, uuid = row.uuid }
		end
	end
	local result = { copies = #copies, separated = 0, failures = {} }
	for index, entry in ipairs(copies) do
		local id, err = Util.getGlobalPhotoIdForPhoto(entry.photo)
		if id then
			local ok, record = LrTasks.pcall(readPhotoIdentity, catalog, PHOTO_ID_CACHE_PREFIX .. entry.uuid)
			if ok and record and not Util.nilOrEmpty(record.previousId) then
				result.separated = result.separated + 1
			end
		else
			local name = entry.photo:getFormattedMetadata("fileName") or entry.uuid
			local copyName = entry.photo:getFormattedMetadata("copyName")
			if not Util.nilOrEmpty(copyName) then
				name = name .. " (" .. copyName .. ")"
			end
			result.failures[#result.failures + 1] = name .. ": " .. tostring(err)
		end
		if onProgress and (index % 50 == 0 or index == #copies) then
			onProgress(index, #copies)
		end
		if index % 50 == 0 then
			LrTasks.yield()
		end
	end
	return result
end

function Util.getStringsFromRelativePath(absolutePath)
	local catalog = LrApplication.activeCatalog()
	local rootFolders = catalog:getFolders()

	for _, folder in ipairs(rootFolders) do
		local rootFolder = folder:getPath()
		log:trace("Root folder: " .. rootFolder)
		local relativePath = LrPathUtils.parent(LrPathUtils.makeRelative(absolutePath, rootFolder))
		if
			relativePath ~= nil
			and string.len(relativePath) > 0
			and string.len(relativePath) < string.len(absolutePath)
		then
			log:trace("Relative path: " .. relativePath)
			relativePath = string.gsub(relativePath, "[/\\\\]", " ")
			relativePath = string.gsub(relativePath, "[^%a%säöüÄÖÜ]", "")
			relativePath = string.gsub(relativePath, "[^%w%s]", "")
			log:trace("Processed relative path: " .. relativePath)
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

function Util.table_size(table)
	local count = 0
	for _ in pairs(table) do
		count = count + 1
	end
	return count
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

function Util.copyLogfilesToDesktop(extraInfo)
	local progressScope = LrProgressScope({
		title = LOC("$$$/LrGeniusAI/PluginInfo/CopyingLogs=Copying log files to Desktop..."),
		canCancel = true,
	})

	local folderName = "LrGenius_" .. Util.formatTimestampSafe(LrDate.currentTime())
	local folder = LrPathUtils.child(LrPathUtils.getStandardFilePath("desktop"), folderName)
	if LrFileUtils.exists(folder) then
		log:trace("Removing pre-existing report folder: " .. folder)
		LrFileUtils.moveToTrash(folder)
	end

	if progressScope:isCanceled() then
		progressScope:done()
		return
	end
	progressScope:setPortionComplete(0.1, 1)

	log:trace("Creating report folder: " .. folder)
	LrFileUtils.createDirectory(folder)

	if extraInfo then
		local reportPath = LrPathUtils.child(folder, "report.txt")
		local f = io.open(reportPath, "w")
		if f then
			f:write("LrGeniusAI Error Report\n")
			f:write("======================\n\n")
			f:write("Date: " .. Util.formatTimestampSafe(LrDate.currentTime()) .. "\n")
			if extraInfo.error then
				f:write("Error: " .. tostring(extraInfo.error) .. "\n")
			end
			if extraInfo.details then
				f:write("Details: " .. tostring(extraInfo.details) .. "\n")
			end
			f:write("\nSystem Info:\n")
			f:write("Lightroom Version: " .. tostring(LrApplication.versionString()) .. "\n")
			f:write("OS: " .. (MAC_ENV and "macOS" or "Windows") .. "\n")
			f:close()
		end
	end

	if progressScope:isCanceled() then
		progressScope:done()
		return
	end
	progressScope:setPortionComplete(0.3, 1)

	local filePath = LrPathUtils.child(folder, "LrGeniusAI.log")
	local logFilePath = Util.getLogfilePath()
	if LrFileUtils.exists(logFilePath) then
		log:trace("Copying local logfile: " .. logFilePath)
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

	log:trace("Fetching server-side logs via streaming API...")
	for i, logInfo in ipairs(logFiles) do
		if progressScope:isCanceled() then
			break
		end

		local targetName = prefix .. logInfo.filename
		local targetPath = LrPathUtils.child(folder, targetName)

		progressScope:setCaption(LOC("$$$/LrGeniusAI/Util/FetchingLog=Fetching ^1...", logInfo.filename))
		local success = SearchIndexAPI.downloadRawLog(logInfo.type, targetPath)

		if success then
			log:trace("Successfully streamed log: " .. logInfo.filename)
		else
			log:trace("Log not available or fetch failed: " .. logInfo.filename)
		end

		progressScope:setPortionComplete(0.5 + (i / #logFiles) * 0.4, 1)
	end

	progressScope:setPortionComplete(1.0, 1)
	progressScope:setCaption(LOC("$$$/LrGeniusAI/common/Done=Done."))
	progressScope:done()

	if LrFileUtils.exists(folder) then
		LrShell.revealInShell(folder)
	else
		ErrorHandler.handleError(LOC("$$$/LrGeniusAI/Util/LogfileCopyFailed=Logfile copy failed"), folder)
	end
end

function Util.getOllamaLogfilePath()
	local macPath = LrPathUtils.getStandardFilePath("home") .. "/.ollama/logs/server.log"
	local winPath = LrPathUtils.getStandardFilePath("home") .. "\\AppData\\Local\\ollama\\server.log"

	if MAC_ENV then
		log:trace("Using macOS path for Ollama log: " .. macPath)
		return macPath
	else
		log:trace("Using Windows path for Ollama log: " .. winPath)
		return winPath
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
-- Returns true if a table is a keyword leaf object.
-- Supported shape: { name = "keyword", synonyms = { ... } }
local function isKeywordLeafObject(value)
	return type(value) == "table" and type(value.name) == "string"
end

local function cleanStringList(rawList, reservedLowered)
	local cleaned = {}
	local seen = {}
	if reservedLowered then
		for _, lowered in ipairs(reservedLowered) do
			seen[lowered] = true
		end
	end
	if type(rawList) ~= "table" then
		return cleaned
	end
	for _, entry in ipairs(rawList) do
		if type(entry) == "string" then
			local text = Util.trim(entry)
			if text ~= "" then
				local lowered = string.lower(text)
				if not seen[lowered] then
					table.insert(cleaned, text)
					seen[lowered] = true
				end
			end
		end
	end
	return cleaned
end

local function sanitizeKeywordLeaf(value)
	if type(value) == "string" then
		local keyword = Util.trim(value)
		if keyword == "" then
			return nil, {}, {}, {}
		end
		return keyword, {}, {}, {}
	end

	if isKeywordLeafObject(value) then
		local keyword = Util.trim(value.name)
		if keyword == "" then
			return nil, {}, {}, {}
		end

		local nameLower = string.lower(keyword)
		local cleanedSynonyms = cleanStringList(value.synonyms, { nameLower })
		local cleanedAliases = cleanStringList(value.aliases, { nameLower })

		-- synonym_aliases must not collide with the translation names themselves.
		local translationLowers = { nameLower }
		for _, syn in ipairs(cleanedSynonyms) do
			table.insert(translationLowers, string.lower(syn))
		end
		local cleanedSynonymAliases = cleanStringList(value.synonym_aliases, translationLowers)

		return keyword, cleanedSynonyms, cleanedAliases, cleanedSynonymAliases
	end

	return nil, {}, {}, {}
end

local function iterateDeterministic(tbl, callback)
	local stringKeys = {}
	local numberKeys = {}
	for key in pairs(tbl) do
		if type(key) == "number" then
			table.insert(numberKeys, key)
		elseif type(key) == "string" then
			table.insert(stringKeys, key)
		end
	end

	table.sort(stringKeys, function(a, b)
		return a < b
	end)
	table.sort(numberKeys, function(a, b)
		return a < b
	end)

	for _, key in ipairs(stringKeys) do
		callback(key, tbl[key])
	end
	for _, key in ipairs(numberKeys) do
		callback(key, tbl[key])
	end
end

---
-- Extracts all keyword leaf names from the hierarchical table.
-- Keeps an optional metadata map with synonyms for structured leaves.
--
-- @param hierarchicalTable The original table with categories.
-- @return table keywordsVal, table keywordsMeta, table orderedIds
--
function Util.extractAllKeywords(hierarchicalTable)
	if hierarchicalTable == nil or type(hierarchicalTable) ~= "table" then
		return {}, {}, {}
	end

	local result = {}
	local meta = {}
	local orderedIds = {}
	local keywordCounter = 0
	local seenKeywords = {}

	local function recurse(tbl, currentPath)
		iterateDeterministic(tbl, function(key, value)
			local keyIsString = type(key) == "string"

			-- Defensive: ignore string keys that are purely numeric, as they are likely
			-- leaked indices from JSON conversion or previous processing.
			local isNumericKey = keyIsString and (tonumber(key) ~= nil)

			if isKeywordLeafObject(value) or type(value) == "string" then
				-- It's a leaf value (string or leaf object)
				local keywordName, synonyms, aliases, synonymAliases = sanitizeKeywordLeaf(value)
				if keywordName and keywordName ~= "" then
					-- Determine the category path for this keyword
					local finalPath = currentPath
					if keyIsString and not isNumericKey and keywordName ~= key then
						-- If the key is a string and different from the name,
						-- it's likely a parent/category name
						if finalPath == "" then
							finalPath = key
						else
							finalPath = finalPath .. " > " .. key
						end
					end

					-- Deduplication: prevent adding same keyword name under same path
					local dedupeKey = finalPath .. "//" .. keywordName
					if not seenKeywords[dedupeKey] then
						keywordCounter = keywordCounter + 1
						local keywordId = "kw_" .. tostring(keywordCounter)
						result[keywordId] = keywordName
						meta[keywordId] = {
							synonyms = synonyms,
							aliases = aliases,
							synonymAliases = synonymAliases,
							path = finalPath,
						}
						table.insert(orderedIds, keywordId)
						seenKeywords[dedupeKey] = true
					end
				end
			elseif type(value) == "table" then
				-- It's a sub-hierarchy
				local subPath = currentPath
				if keyIsString and not isNumericKey then
					if subPath == "" then
						subPath = key
					else
						subPath = subPath .. " > " .. key
					end
				end
				recurse(value, subPath)
			end
		end)
	end

	recurse(hierarchicalTable, "")

	log:trace("Extracted keywords: " .. Util.dumpTable(result))

	return result, meta, orderedIds
end

---
-- Recursively rebuilds the hierarchical table structure based on a
-- list of selected keywords.
--
-- @param originalTable The original multidimensional table, used as a structural template.
-- @param keywordsVal A table mapping keyword keys to their values.
-- @param keywordsSel A table indicating which keywords are selected (key = true).
-- @param keywordsMeta Optional metadata table with synonyms for each keyword key.
-- @return A new hierarchical table containing only the selected keywords.
--
function Util.rebuildTableFromKeywords(originalTable, keywordsVal, keywordsSel, keywordsMeta)
	local keywordCounter = 0

	local function buildKeywordLeaf(keywordId, fallbackValue, fallback)
		if not keywordsSel[keywordId] then
			return nil
		end
		local newKeyword = keywordsVal[keywordId] or fallbackValue
		if not newKeyword or Util.trim(newKeyword) == "" then
			return nil
		end
		newKeyword = Util.trim(newKeyword)
		local meta = keywordsMeta and keywordsMeta[keywordId] or nil
		fallback = fallback or {}
		local synonyms = (meta and meta.synonyms) or fallback.synonyms or {}
		local aliases = (meta and meta.aliases) or fallback.aliases or {}
		local synonymAliases = (meta and meta.synonymAliases) or fallback.synonymAliases or {}

		local hasExtra = (synonyms and #synonyms > 0)
			or (aliases and #aliases > 0)
			or (synonymAliases and #synonymAliases > 0)
		if not hasExtra then
			return newKeyword
		end

		local leaf = { name = newKeyword }
		if synonyms and #synonyms > 0 then
			leaf.synonyms = Util.deepcopy(synonyms)
		end
		if aliases and #aliases > 0 then
			leaf.aliases = Util.deepcopy(aliases)
		end
		if synonymAliases and #synonymAliases > 0 then
			leaf.synonym_aliases = Util.deepcopy(synonymAliases)
		end
		return leaf
	end

	local function recurse(tbl)
		local newTbl = {}
		iterateDeterministic(tbl, function(key, value)
			if type(value) == "table" and not isKeywordLeafObject(value) then
				local child = recurse(value)
				if next(child) ~= nil then
					newTbl[key] = child
				end
				return
			end

			keywordCounter = keywordCounter + 1
			local keywordId = "kw_" .. tostring(keywordCounter)

			if type(value) == "string" then
				local leafValue = buildKeywordLeaf(keywordId, value, {})
				if leafValue ~= nil then
					newTbl[#newTbl + 1] = leafValue
				end
			elseif isKeywordLeafObject(value) then
				local leafValue = buildKeywordLeaf(keywordId, value.name, {
					synonyms = value.synonyms or {},
					aliases = value.aliases or {},
					synonymAliases = value.synonym_aliases or {},
				})
				if leafValue ~= nil then
					newTbl[#newTbl + 1] = leafValue
				end
			end
		end)
		return newTbl
	end

	return recurse(originalTable)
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
-- Builds a hierarchical keyword table from a list of full path strings.
-- Each item in pathsWithMeta should be { path = "A > B > C", synonyms = { ... } }
-- @param pathsWithMeta table list of paths and synonyms.
-- @return hierarchical table
--
function Util.buildHierarchyFromPaths(pathsWithMeta)
	local root = {}
	for _, item in ipairs(pathsWithMeta) do
		local parts = Util.split(item.path, ">")
		if #parts > 0 then
			local current = root
			for i = 1, #parts - 1 do
				local catName = Util.trim(parts[i])
				if catName ~= "" then
					if current[catName] == nil then
						current[catName] = {}
					end
					current = current[catName]
				end
			end

			local leafName = Util.trim(parts[#parts])
			if leafName ~= "" then
				local hasSynonyms = item.synonyms and #item.synonyms > 0
				local hasAliases = item.aliases and #item.aliases > 0
				local hasSynonymAliases = item.synonymAliases and #item.synonymAliases > 0
				local leafNode
				if hasSynonyms or hasAliases or hasSynonymAliases then
					leafNode = { name = leafName }
					if hasSynonyms then
						leafNode.synonyms = item.synonyms
					end
					if hasAliases then
						leafNode.aliases = item.aliases
					end
					if hasSynonymAliases then
						leafNode.synonym_aliases = item.synonymAliases
					end
				else
					leafNode = leafName
				end
				table.insert(current, leafNode)
			end
		end
	end
	return root
end

---
-- Converts an LrKeyword object to a string representing its full hierarchy.
-- Format: Parent-Keyword>Parent-Keyword>...>Keyword
-- @param keyword The LrKeyword object.
-- @return A string with the full keyword path.
--
function Util.keywordToHierarchyString(keyword)
	local parts = {}
	local current = keyword
	while current do
		table.insert(parts, 1, current:getName())
		current = current:getParent()
	end
	return table.concat(parts, ">")
end

---
-- Converts a hierarchy string (Parent-Keyword>...>Keyword) into a hierarchy of LrKeyword objects.
-- If the hierarchy does not exist, it will be created.
-- The parent keywords are created with includeOnExport = false, the deepest keyword with includeOnExport = true.
-- Returns the deepest LrKeyword object.
-- @param hierarchyString The string to convert.
-- @return The deepest LrKeyword object representing the hierarchy.
--

function Util.hierarchyStringToOrCreateKeyword(hierarchyString)
	local catalog = LrApplication.activeCatalog()
	local keywordNames = Util.string_split(hierarchyString, ">")
	local parent = nil
	local keywordObj = nil

	catalog:withWriteAccessDo("CreateKeywordHierarchy", function()
		for i, name in ipairs(keywordNames) do
			local includeOnExport = (i == #keywordNames)
			keywordObj = catalog:createKeyword(name, nil, includeOnExport, parent, true)
			parent = keywordObj
		end
	end, Defaults.catalogWriteAccessOptions)

	return keywordObj
end

---
-- Converts a multidimensional Lua table of keywords and parent keywords
-- into a string of keywords separated by ';'.
-- Each keyword is represented in the format Parent>Parent>...>Keyword.
-- Example input:
-- {
--   Location = { Europe = { City = { "Berlin", "Hamburg" } }, Country = { "Germany" } },
--   Plants = { Type = { "Tree", "Bush" }, "Oak" }
-- }
-- Output: "Location>Europe>City>Berlin;Location>Europe>City>Hamburg;Location>Country>Germany;Plants>Type>Tree;Plants>Type>Bush;Plants>Oak"
--
-- @param keywordTable The multidimensional table.
-- @return A string with all keywords in hierarchy format, separated by ';'.
--
function Util.keywordTableToHierarchyStringList(keywordTable)
	local result = {}

	local function recurse(tbl, path)
		for k, v in pairs(tbl) do
			if type(v) == "table" then
				-- If the key is a number, treat v as a leaf keyword
				if type(k) == "number" then
					table.insert(result, table.concat(path, ">") .. ">" .. v)
				else
					-- Otherwise, k is a parent keyword
					local newPath = Util.deepcopy(path) or {}
					table.insert(newPath, k)
					recurse(v, newPath)
				end
			else
				-- v is a leaf keyword, k is parent or index
				if type(k) == "number" then
					table.insert(result, table.concat(path, ">") .. ">" .. v)
				else
					table.insert(result, table.concat(path, ">") .. ">" .. k .. ">" .. v)
				end
			end
		end
	end

	recurse(keywordTable, {})
	return table.concat(result, ";")
end

function Util.keywordTableToStringList(keywordTable)
	local result = {}

	local function recurse(tbl, path)
		for _, v in pairs(tbl) do
			if type(v) == "string" then
				table.insert(result, v)
			elseif type(v) == "table" then
				recurse(v, path)
			end
		end
	end

	recurse(keywordTable, {})
	log:trace(table.concat(result, ";"))
	return table.concat(result, ";")
end

function Util.get_keys(t)
	local keys = {}
	for key, _ in pairs(t) do
		table.insert(keys, key)
	end
	return keys
end

---
-- Frees the models the backend is holding in memory, on demand.
--
-- The backend loads the two SigLIP2 towers, the face pair and BioCLIP lazily
-- and drops them again after 30 minutes without a request. Until this existed
-- the only way to hand that memory back sooner was to quit Lightroom: the
-- plug-in called `/server/unload` from its shutdown function and nowhere else,
-- so a session that indexed a catalog and then sat idle kept several GB
-- resident with no way to release it (#405).
--
-- Nothing is lost by unloading. Each model is loaded again the next time it is
-- needed — the first analysis, search or cull after this costs a few seconds —
-- and the index, the database and the models on disk are untouched.
--
-- Deliberately does not start the backend. Unloading is only meaningful
-- against a running server, and starting one in order to empty it would be the
-- opposite of what the button is for.
function Util.unloadModelsDialog()
	if not SearchIndexAPI.pingServer() then
		LrDialogs.message(
			"AI models",
			"The backend is not running, so there are no models in memory. Nothing was changed.",
			"info"
		)
		return
	end

	if SearchIndexAPI.unloadResources() then
		log:trace("Backend models unloaded on request")
		LrDialogs.message(
			"AI models unloaded",
			"The models were released and the memory they were holding is free.\n\nThe next analysis, search or cull loads them again, which takes a few seconds.",
			"info"
		)
	else
		ErrorHandler.handleError(
			"Could not unload the AI models",
			"The backend did not answer the unload request. It may have stopped in the meantime — check the server status and try again."
		)
	end
end

function Util.waitForServerDialog(options)
	options = options or {}

	local function showVersionMismatchDialog(message)
		-- The version numbers alone are not actionable; say what to do about them.
		LrDialogs.message(
			"Plugin/Backend version mismatch",
			(message or "Version check failed.")
				.. "\n\nUpdate the LrGeniusAI plugin and the server so both run the same version, then restart Lightroom.",
			"critical"
		)
	end
	if SearchIndexAPI.pingServer() then
		local compatible, versionMessage = SearchIndexAPI.ensureVersionCompatibility()
		if compatible then
			-- Deep health check for soft warnings
			local report = Util.checkPluginHealth(options)
			if not report.healthy then
				return Util.showHealthIssuesDialog(report)
			end
			-- Check for updates via backend if enabled
			if prefs.periodicalUpdateCheck then
				LrTasks.startAsyncTask(function()
					require("UpdateCheck")
					UpdateCheck.checkForNewVersionInBackground()
				end)
			end
			return true
		end

		-- If the backend is local and currently running an older process, we can restart it
		-- once and then re-check compatibility (covers "stale backend still running").
		if SearchIndexAPI.isBackendOnLocalhost() then
			log:trace("Backend version mismatch detected; attempting local backend restart once.")

			-- Best-effort: try graceful shutdown first; structured lifecycle will escalate if needed.
			LrTasks.pcall(function()
				SearchIndexAPI.shutdownServer({
					graceSeconds = 5,
					forceWaitSeconds = 5,
					pollIntervalSeconds = 0.5,
					shutdownRequestTimeoutSeconds = 5,
				})
			end)

			LrTasks.sleep(1)
			LrTasks.pcall(function()
				SearchIndexAPI.startServer({ readyTimeoutSeconds = 120 })
			end)

			if SearchIndexAPI.pingServer() then
				local compatible2, versionMessage2 = SearchIndexAPI.ensureVersionCompatibility()
				if compatible2 then
					-- Deep health check for soft warnings
					local report = Util.checkPluginHealth(options)
					if not report.healthy then
						return Util.showHealthIssuesDialog(report)
					end
					-- Check for updates via backend if enabled
					if prefs.periodicalUpdateCheck then
						LrTasks.startAsyncTask(function()
							require("UpdateCheck")
							UpdateCheck.checkForNewVersionInBackground()
						end)
					end
					return true
				end
				versionMessage = versionMessage2 or versionMessage
			end
		end

		showVersionMismatchDialog(versionMessage)
		return false
	end

	local result = false

	LrFunctionContext.callWithContext("WaitForServerContext", function(waitContext)
		local progressScope = LrDialogs.showModalProgressDialog({
			title = LOC("$$$/lrc-ai-assistant/WaitForServer/title=LrGeniusAI"),
			caption = LOC("$$$/lrc-ai-assistant/WaitForServer/caption=Waiting for LrGeniusAI database to load..."),
			cannotCancel = false,
			functionContext = waitContext,
		})

		local elapsedTime = 0
		local timeout = 120 -- 120 seconds timeout

		while not progressScope:isCanceled() and elapsedTime < timeout do
			if SearchIndexAPI.pingServer() then
				local compatible, versionMessage = SearchIndexAPI.ensureVersionCompatibility()
				progressScope:done()
				if compatible then
					-- Deep health check for soft warnings
					local report = Util.checkPluginHealth(options)
					if not report.healthy then
						result = Util.showHealthIssuesDialog(report)
					else
						-- Check for updates via backend if enabled
						if prefs.periodicalUpdateCheck then
							LrTasks.startAsyncTask(function()
								require("UpdateCheck")
								UpdateCheck.checkForNewVersionInBackground()
							end)
						end
						result = true
					end
					return
				end

				-- If we found a mismatch after the server started (likely a stale backend),
				-- restart it once and re-check.
				if SearchIndexAPI.isBackendOnLocalhost() then
					log:trace("Backend version mismatch detected after ping; restarting local backend once.")

					LrTasks.pcall(function()
						SearchIndexAPI.shutdownServer({
							graceSeconds = 5,
							forceWaitSeconds = 5,
							pollIntervalSeconds = 0.5,
							shutdownRequestTimeoutSeconds = 5,
						})
					end)
					LrTasks.sleep(1)
					LrTasks.pcall(function()
						SearchIndexAPI.startServer({ readyTimeoutSeconds = 120 })
					end)

					-- Re-check compatibility immediately (without restarting the modal loop).
					if SearchIndexAPI.pingServer() then
						local compatible2, versionMessage2 = SearchIndexAPI.ensureVersionCompatibility()
						if compatible2 then
							-- Deep health check for soft warnings
							local report = Util.checkPluginHealth(options)
							if not report.healthy then
								result = Util.showHealthIssuesDialog(report)
							else
								-- Check for updates via backend if enabled
								if prefs.periodicalUpdateCheck then
									LrTasks.startAsyncTask(function()
										require("UpdateCheck")
										UpdateCheck.checkForNewVersionInBackground()
									end)
								end
								result = true
							end
							return
						end
						versionMessage = versionMessage2 or versionMessage
					end
				end

				showVersionMismatchDialog(versionMessage)
				result = false
				return
			end
			LrTasks.sleep(0.5) -- Poll every 500ms
			elapsedTime = elapsedTime + 0.5
			progressScope:setPortionComplete(elapsedTime, timeout)
		end

		if elapsedTime >= timeout then
			progressScope:done()
			-- Diagnose and show detailed error
			local diag = SearchIndexAPI.diagnoseStartupFailure()
			Util.showDiagnosticFailureDialog(diag)
			result = false
		end
	end)

	return result
end

--- Bare check/cross icon reflecting a property, for use next to a status text
-- that says more than the icon can (a tri-state, a reason, a colour).
-- @param f the LrView factory
-- @param key name of the property driving the icon
-- @param isOk optional predicate mapping the property value to a boolean;
--        defaults to the value's own truthiness
function Util.statusIcon(f, key, isOk)
	return f:picture({
		value = LrView.bind({
			key = key,
			transform = function(value)
				local ok
				if isOk then
					ok = isOk(value)
				else
					ok = value
				end
				return _PLUGIN:resourceId(ok and "ok.png" or "nok.png")
			end,
		}),
		width = 16,
		height = 16,
	})
end

--- Read-only status indicator: a check or cross icon plus a label.
-- Used instead of a permanently disabled checkbox, which looks like a control
-- the user could toggle but cannot.
-- @param f the LrView factory
-- @param key name of the boolean property driving the icon
-- @param title the label shown next to the icon
function Util.statusIndicator(f, key, title)
	return f:row({
		spacing = f:label_spacing(),
		Util.statusIcon(f, key),
		f:static_text({ title = title }),
	})
end

function Util.showDiagnosticFailureDialog(diag)
	local f = LrView.osFactory()

	local message =
		LOC("$$$/LrGeniusAI/Health/BackendCritical=The local backend server is not running and could not be started.")
	local hint

	if diag.binaryMissing then
		hint = LOC(
			"$$$/LrGeniusAI/Diagnostics/BinaryMissingHint=Please reinstall the LrGeniusAI plugin or check if your antivirus has quarantined the 'lrgenius-server' file."
		)
	elseif diag.portBusy then
		hint = LOC(
			"$$$/LrGeniusAI/Diagnostics/PortBusyHint=Please close other applications like Ollama or another instance of Lightroom that might be using this port."
		)
	else
		hint = LOC(
			"$$$/LrGeniusAI/Onboarding/BackendHint=If the server fails to start, check if another application is using port 19819 or if your firewall is blocking it."
		)
	end

	-- Built as a flat table and handed to f:column() in one call. Appending to
	-- an already-constructed column does nothing, which is why the log snippet
	-- below never reached the user (issue #313).
	local rows = {
		f:static_text({
			title = message,
			font = "<system/bold>",
			text_color = LrColor(1, 0, 0),
		}),
		f:static_text({
			title = LOC("$$$/LrGeniusAI/Health/FixIt=How to fix it:"),
			font = "<system/bold>",
		}),
		f:static_text({
			title = hint,
			width_in_chars = 60,
		}),
	}

	if diag.logSnippet then
		rows[#rows + 1] = f:spacer({ height = 10 })
		rows[#rows + 1] = f:static_text({ title = LOC("$$$/LrGeniusAI/Diagnostics/LogSnippet=Recent server errors:") })
		rows[#rows + 1] = f:edit_field({
			value = diag.logSnippet,
			width_in_chars = 60,
			height_in_lines = 10,
			enabled = false,
		})
	end

	local contents = f:column({
		spacing = f:control_spacing(),
		unpack(rows),
	})

	local result = LrDialogs.presentModalDialog({
		title = LOC("$$$/LrGeniusAI/Health/DialogTitle=LrGeniusAI System Check"),
		contents = contents,
		actionVerb = LOC("$$$/LrGeniusAI/Health/OpenWizard=Run Setup Wizard"),
		cancelVerb = LOC("$$$/LrGeniusAI/common/Close=Close"),
	})

	if result == "ok" then
		OnboardingWizard.show(true)
	end
end

function Util.checkPluginHealth(options)
	options = options or {}
	local health = SearchIndexAPI.getDetailedHealth()
	local report = {
		healthy = true,
		critical = false,
		issues = {},
		diagnostics = nil,
	}

	if not health.backend then
		report.healthy = false
		report.critical = true
		report.diagnostics = SearchIndexAPI.diagnoseStartupFailure()
		table.insert(report.issues, {
			title = LOC("$$$/LrGeniusAI/Health/BackendFailed=Backend server is not reachable."),
			hint = LOC(
				"$$$/LrGeniusAI/Health/BackendCritical=The local backend server is not running and could not be started."
			),
			critical = true,
		})
	end

	if not health.clip and (options.requireClip or prefs.useClip) then
		report.healthy = false
		table.insert(report.issues, {
			title = LOC("$$$/LrGeniusAI/Health/ClipMissing=AI search model is missing."),
			hint = LOC(
				"$$$/LrGeniusAI/Health/ClipMissingHint=Smart photo search will be disabled. You can download the model in the Setup Wizard."
			),
			critical = false,
		})
	end

	if not SearchIndexAPI.hasAnyLlmProvider(health) then
		report.healthy = false
		table.insert(report.issues, {
			title = LOC("$$$/LrGeniusAI/Health/ApiKeysMissing=No AI providers configured for AI generation."),
			hint = "Download a local AI model, start Ollama or LM Studio, or add a key or your own AI server "
				.. "under Plug-in Manager → Optional AI providers to generate keywords and descriptions.",
			critical = options.requireProviders == true,
		})
		if options.requireProviders then
			report.critical = true
		end
	end

	return report
end

function Util.showHealthIssuesDialog(report)
	local f = LrView.osFactory()

	local issues = report.issues or {}

	-- A dialog that says "we found some issues" and then lists none tells the
	-- user nothing they can act on, which is exactly the failure the "errors
	-- must surface" rule exists to prevent. If the report ever arrives without
	-- its reasons, say so and point at the log rather than showing a blank box.
	if #issues == 0 then
		issues = {
			{
				title = "The system check reported a problem but could not identify it.",
				hint = "Please open Plug-in Manager > LrGeniusAI > Show logfile and include the log if you report this.",
				critical = false,
			},
		}
	end

	-- Children must be passed to f:column() in one go: the view is built from
	-- this table at construction time, so rows appended to the finished column
	-- afterwards are silently dropped and never rendered (issue #313).
	local rows = {
		f:static_text({
			title = LOC(
				"$$$/LrGeniusAI/Health/IssuesFound=We found some issues that might prevent the plugin from working correctly:"
			),
			font = "<system/bold>",
		}),
	}

	for _, issue in ipairs(issues) do
		rows[#rows + 1] = f:row({
			f:static_text({
				title = "• " .. issue.title,
				text_color = issue.critical and LrColor(1, 0, 0) or LrColor(0.8, 0.8, 0),
				font = issue.critical and "<system/bold>" or "<system>",
			}),
		})
		rows[#rows + 1] = f:row({
			f:spacer({ width = 20 }),
			f:static_text({
				title = issue.hint,
				width_in_chars = 60,
				size = "small",
			}),
		})
	end

	local contents = f:column({
		spacing = f:control_spacing(),
		unpack(rows),
	})

	local result = LrDialogs.presentModalDialog({
		title = LOC("$$$/LrGeniusAI/Health/DialogTitle=LrGeniusAI System Check"),
		contents = contents,
		actionVerb = report.critical and LOC("$$$/LrGeniusAI/Health/OpenWizard=Run Setup Wizard")
			or LOC("$$$/LrGeniusAI/Health/IgnoreAndContinue=Ignore and Continue"),
		cancelVerb = LOC("$$$/LrGeniusAI/common/Cancel=Cancel"),
		otherVerb = not report.critical and LOC("$$$/LrGeniusAI/Health/OpenWizard=Run Setup Wizard") or nil,
	})

	if result == "ok" then
		if report.critical then
			OnboardingWizard.show(true)
			return false
		else
			return true -- Ignored and continue
		end
	elseif result == "other" then
		OnboardingWizard.show(true)
		return false
	end

	return false
end

---
-- Adds a photo to the "Rejected AI Descriptions" collection (under set "LrGeniusAI").
-- Finds or creates the set and collection by name, then adds the photo.
-- @param photo LrPhoto
-- @param writeOptions optional; e.g. Defaults.catalogWriteAccessOptions
--
function Util.addPhotoToRejectedDescriptionsCollection(photo, writeOptions)
	if not photo then
		return
	end
	writeOptions = writeOptions or { timeout = 60 }
	local catalog = LrApplication.activeCatalog()
	local setName = LOC("$$$/LrGeniusAI/Rejected/CollectionSetName=LrGeniusAI")
	local collName = LOC("$$$/LrGeniusAI/Rejected/CollectionName=Rejected AI Descriptions")

	-- Creating a collection (or collection set) and then immediately reading/using
	-- it in the same withWriteAccessDo call can fail with a "can't get collection
	-- info" error because the object isn't fully committed until the write-access
	-- block exits. Use separate blocks, matching the pattern used elsewhere
	-- (TaskFindSimilarFaces.lua, TaskFindSimilarImages.lua, TaskPeople.lua, TaskSemanticSearch.lua).
	local collectionSet
	catalog:withWriteAccessDo(
		LOC("$$$/LrGeniusAI/Rejected/CreateCollectionSet=Create LrGeniusAI Collection Set"),
		function()
			local children = catalog:getChildCollections()
			if children then
				for _, child in ipairs(children) do
					if child:type() == "LrCollectionSet" and child:getName() == setName then
						collectionSet = child
						break
					end
				end
			end
			if not collectionSet then
				collectionSet = catalog:createCollectionSet(setName, nil, true)
			end
		end,
		writeOptions
	)
	if not collectionSet then
		log:error("Util.addPhotoToRejectedDescriptionsCollection: could not create/find collection set")
		return
	end

	local collection
	catalog:withWriteAccessDo(
		LOC("$$$/LrGeniusAI/Rejected/CreateCollection=Create Rejected AI Descriptions Collection"),
		function()
			local collChildren = collectionSet:getChildCollections()
			if collChildren then
				for _, c in ipairs(collChildren) do
					if c:type() == "LrCollection" and c:getName() == collName then
						collection = c
						break
					end
				end
			end
			if not collection then
				collection = catalog:createCollection(collName, collectionSet, false)
			end
		end,
		writeOptions
	)
	if not collection then
		log:error("Util.addPhotoToRejectedDescriptionsCollection: could not create/find collection")
		return
	end

	catalog:withWriteAccessDo(LOC("$$$/LrGeniusAI/Rejected/AddToCollection=Add to Rejected AI Descriptions"), function()
		collection:addPhotos({ photo })
	end, writeOptions)
end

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
-- Flattens a keyword-category structure into a plain list of names.
--
-- Accepts both shapes the plugin sends as `keyword_categories`: the flat array
-- from KeywordConfigProvider, and the nested tree from
-- MetadataManager.getCatalogKeywordHierarchy() (parent name -> child table).
-- Every node name is returned, at every depth, because the backend derives its
-- category labels from that tree and a name at any level can end up as one.
--
-- @param categories table|nil Flat array or nested table of category names.
-- @return table Array of names, in no particular order, with duplicates kept.
--
function Util.flattenKeywordCategoryNames(categories)
	local names = {}
	if type(categories) ~= "table" then
		return names
	end
	local seenTables = {}
	local function recurse(node)
		if seenTables[node] then -- a malformed/cyclic table must not hang the task
			return
		end
		seenTables[node] = true
		for key, value in pairs(node) do
			if type(key) == "string" then
				table.insert(names, key)
			end
			if type(value) == "string" then
				table.insert(names, value)
			elseif type(value) == "table" then
				recurse(value)
			end
		end
	end
	recurse(categories)
	return names
end

---
-- Picks the catalog keyword vocabulary to send to the LLM.
--
-- Selection is by usage: the keywords applied to the most photos are the ones
-- the model should reuse, and a big catalog has far more keywords than fit in a
-- prompt. Category names are pinned — they are the labels the model must sort
-- into, so they survive the cap regardless of how often they are used, and they
-- are merged into this one list instead of being repeated as separate
-- vocabulary entries.
--
-- The selected names come back sorted alphabetically, not by count. This block
-- is run-constant context in the backend prompt, so a stable order keeps the
-- cacheable prefix identical between runs when the selected *set* has not
-- changed — which is the common case, since ordinary tagging shifts counts
-- without changing which keywords are the popular ones.
--
-- @param entries table Array of { name = string, count = number }.
-- @param limit number|nil Maximum names to return (default 500).
-- @param options table|nil { pinned = array of names always included }.
-- @return table Array of keyword names, alphabetically sorted.
--
function Util.rankKeywordsByUsage(entries, limit, options)
	limit = tonumber(limit) or 500
	options = options or {}

	local selected = {} -- lowercased name -> display name
	local selectedCount = 0

	local function claim(name)
		if type(name) ~= "string" then
			return false
		end
		local trimmed = name:gsub("^%s*(.-)%s*$", "%1")
		if trimmed == "" then
			return false
		end
		local key = trimmed:lower()
		if selected[key] then
			return false
		end
		selected[key] = trimmed
		selectedCount = selectedCount + 1
		return true
	end

	-- Pinned names first: they take their slots before the cap applies.
	for _, name in ipairs(options.pinned or {}) do
		if selectedCount >= limit then
			break
		end
		claim(name)
	end

	-- Fold duplicate names (the same word under two parents is one term to the
	-- model) by summing their photo counts.
	local totals, order = {}, {}
	for _, entry in ipairs(entries or {}) do
		if type(entry) == "table" and type(entry.name) == "string" then
			local trimmed = entry.name:gsub("^%s*(.-)%s*$", "%1")
			local key = trimmed:lower()
			if trimmed ~= "" and not selected[key] then
				if not totals[key] then
					totals[key] = { name = trimmed, count = 0 }
					table.insert(order, key)
				end
				totals[key].count = totals[key].count + (tonumber(entry.count) or 0)
			end
		end
	end

	local ranked = {}
	for _, key in ipairs(order) do
		table.insert(ranked, totals[key])
	end
	table.sort(ranked, function(a, b)
		if a.count ~= b.count then
			return a.count > b.count
		end
		return a.name < b.name -- ties resolved by name so the result is deterministic
	end)

	for _, entry in ipairs(ranked) do
		if selectedCount >= limit then
			break
		end
		claim(entry.name)
	end

	local result = {}
	for _, name in pairs(selected) do
		table.insert(result, name)
	end
	table.sort(result)
	return result
end

---
-- The on-device model families an indexing run needs, given its `tasks` array.
--
-- Only the models the backend loads itself are listed. `metadata` runs on an
-- LLM, so it has no entry — a metadata-only run needs nothing downloaded.
--
-- `cull` maps to the face model because the fast cull ingest still scores face
-- quality (the backend's `compute_faces = has_task("faces") || cull_pass`);
-- it deliberately skips the embedding, so it does not need `clip`.
--
-- @param tasks table Array of task names as sent to /v1/index/photos.
-- @return table Array of family ids, in the order /v1/models/assets reports them.
--
function Util.requiredModelFamilies(tasks)
	if type(tasks) ~= "table" then
		return {}
	end
	local needed = {}
	for _, task in ipairs(tasks) do
		if task == "embeddings" then
			needed.clip = true
			needed.aesthetic = true
		elseif task == "faces" then
			-- Eye state, smile and gaze are read from the faces found, by a
			-- model of their own (MediaPipe's face mesh and blendshapes).
			needed.face = true
			needed.face_state = true
		elseif task == "cull" then
			-- The fast cull ingest also scores each photo's aesthetic, and
			-- finds its subject to measure focus on it.
			needed.face = true
			needed.face_state = true
			needed.aesthetic = true
			needed.subject = true
		elseif task == "species" then
			needed.bioclip = true
		end
	end
	-- Fixed order rather than pairs(): the result reaches a dialog, and a list
	-- that reshuffles between runs reads like a different problem each time.
	local result = {}
	for _, id in ipairs({ "clip", "aesthetic", "face", "face_state", "subject", "bioclip" }) do
		if needed[id] then
			table.insert(result, id)
		end
	end
	return result
end

---
-- Which of the families a run needs are not downloaded yet.
--
-- Takes the `families` array from /v1/models/assets. A family the run does not
-- need is ignored however unready it is, and a required family the backend
-- does not report at all is treated as present: an older backend that has
-- never heard of it must not block a run it can perform perfectly well.
--
-- @param families table `families` from /v1/models/assets.
-- @param requiredIds table Array of family ids from Util.requiredModelFamilies.
-- @return table Array of { id, name, approx_bytes } per missing family, in required order.
--
function Util.missingModelFamilies(families, requiredIds)
	if type(families) ~= "table" or type(requiredIds) ~= "table" then
		return {}
	end
	local byId = {}
	for _, family in ipairs(families) do
		if type(family) == "table" and family.id then
			byId[family.id] = family
		end
	end
	local missing = {}
	for _, id in ipairs(requiredIds) do
		local family = byId[id]
		if family ~= nil and not family.ready then
			table.insert(missing, {
				id = id,
				name = family.name or id,
				approx_bytes = tonumber(family.approx_bytes) or 0,
			})
		end
	end
	return missing
end

---
-- How much of the catalog a text search can actually reach.
--
-- A semantic search only sees photos that have a SigLIP embedding, so a
-- half-indexed catalog answers "nothing found" for a subject that is sitting
-- right there. The search dialog says so up front instead of letting an empty
-- result read as an empty catalog.
--
-- The catalog's own count is the denominator when it is known: the backend's
-- `total` counts only photos it has already seen, which by definition cannot
-- reveal the ones that were never indexed at all. Falls back to the backend's
-- figure when the catalog count is unavailable.
--
-- @param stats table|nil The /v1/db/stats response.
-- @param catalogPhotoCount number|nil Photos in the Lightroom catalog.
-- @return table|nil { total, searchable, unsearchable }, or nil when unknown.
--
function Util.searchCoverage(stats, catalogPhotoCount)
	local photos = type(stats) == "table" and stats.photos or nil
	if type(photos) ~= "table" then
		return nil
	end
	local withEmbedding = tonumber(photos.with_embedding)
	local backendTotal = tonumber(photos.total)
	if withEmbedding == nil then
		return nil
	end
	local total = tonumber(catalogPhotoCount) or backendTotal
	if total == nil then
		return nil
	end
	-- Clamped rather than trusted: rows survive the photos they describe (the
	-- backend never physically deletes), so a catalog that has shrunk can
	-- report more embeddings than photos, and a negative "missing" count would
	-- be worse than no warning at all.
	local searchable = math.min(withEmbedding, total)
	if searchable < 0 then
		searchable = 0
	end
	-- Embeddings from a previous search model are stored but compare with
	-- nothing the search embeds now, so they are not searchable either. They
	-- are a part of `withEmbedding`, hence the clamp to it.
	local outdated = math.max(0, math.min(tonumber(photos.with_outdated_embedding) or 0, searchable))
	local current = searchable - outdated
	return {
		total = total,
		searchable = current,
		unsearchable = total - current,
		-- Of the unsearchable ones: indexed with the previous model, and
		-- never indexed at all. Different instructions in the dialog.
		outdated = outdated,
		unindexed = total - searchable,
	}
end

---
-- A download size a person can judge a "download now?" prompt against.
--
-- Picks the unit rather than always reporting GB: the face model is ~0.09 GB,
-- which reads as "nothing is there" next to a real figure of 94 MB.
--
-- @param bytes number Size in bytes.
-- @return string e.g. "94 MB" or "2.3 GB".
--
function Util.formatDownloadSize(bytes)
	local n = tonumber(bytes) or 0
	if n < 0 then
		n = 0
	end
	if n >= 1e9 then
		return string.format("%.1f GB", n / 1e9)
	end
	return string.format("%.0f MB", n / 1e6)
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
-- Whether a culling preset judges the moment: emotion, expression, action.
--
-- Mirrors the backend presets, where every one but `default` gives the moment
-- weight. `default` spans every genre and has no moment question that is right
-- for all of them. The moment is read from the SigLIP2 embedding, which is
-- why this decides what the cull prep pass computes. `auto` counts too: it
-- chooses each burst's preset from the genre, which is read from the same
-- embedding.
--
-- @param preset string|nil Culling preset name.
-- @return boolean
--
function Util.cullPresetJudgesMoment(preset)
	return type(preset) == "string" and preset ~= "" and preset ~= "default"
end

local CULL_PRESET_NAMES = {
	auto = "Auto by genre",
	default = "Default",
	event = "Event",
	portrait = "Portrait",
	sports = "Sports",
	street = "Street",
	wildlife = "Wildlife",
}

---
-- The preset line of the cull's completion message.
--
-- Under `auto` the backend says how many groups each preset ranked
-- (`summary.presets`), which is what the genre chose: most groups first.
-- Otherwise the one preset of the run.
--
-- @param summary table|nil The `/v1/cull/grade` summary.
-- @param requested string|nil The preset the dialog asked for.
-- @return string
--
function Util.cullPresetSummary(summary, requested)
	summary = type(summary) == "table" and summary or {}
	local chosen = {}
	if type(summary.presets) == "table" then
		for name, count in pairs(summary.presets) do
			if type(count) == "number" and count > 0 then
				chosen[#chosen + 1] = { name = name, count = count }
			end
		end
	end
	if #chosen == 0 then
		local name = summary.culling_preset or requested or "default"
		return CULL_PRESET_NAMES[name] or tostring(name)
	end
	table.sort(chosen, function(a, b)
		if a.count ~= b.count then
			return a.count > b.count
		end
		return a.name < b.name
	end)
	local parts = {}
	for _, entry in ipairs(chosen) do
		parts[#parts + 1] = string.format(
			"%s %d %s",
			CULL_PRESET_NAMES[entry.name] or entry.name,
			entry.count,
			entry.count == 1 and "group" or "groups"
		)
	end
	return "Auto by genre (" .. table.concat(parts, ", ") .. ")"
end

---
-- The index tasks the cull prep pass sends for a preset.
--
-- `cull` alone is the fast path: pHash, image metrics, face quality, no
-- embedding. A preset that judges the moment adds `embeddings`, because
-- without one the backend has nothing to judge it from and quietly ranks on
-- sharpness alone — the very gap the moment exists to close.
--
-- Key people add `faces`: telling people apart needs face recognition, which
-- the fast pass leaves out.
--
-- @param preset string|nil Culling preset name.
-- @param keyPeople boolean|nil Whether the cull judges by key people.
-- @return table Task names.
--
function Util.cullPrepTasks(preset, keyPeople)
	local tasks = { "cull" }
	if Util.cullPresetJudgesMoment(preset) then
		table.insert(tasks, "embeddings")
	end
	if keyPeople then
		table.insert(tasks, "faces")
	end
	return tasks
end

---
-- The request fields for what the cull keeps: nothing for "the pick of every
-- burst", `target_count` for a number of photos, `target_fraction` for a
-- share (in percent in the dialog), and `highlights_count` when above 0.
--
-- @param mode string|nil "burst", "count" or "percent".
-- @param amount number|nil The number, or the percentage.
-- @param highlights number|nil How many highlights.
-- @return table
--
function Util.cullTargetFields(mode, amount, highlights)
	local fields = {}
	amount = tonumber(amount)
	if mode == "count" and amount and amount >= 1 then
		fields.target_count = math.floor(amount + 0.5)
	elseif mode == "percent" and amount and amount > 0 then
		fields.target_fraction = math.min(amount, 100) / 100
	end
	highlights = tonumber(highlights)
	if highlights and highlights >= 1 then
		fields.highlights_count = math.floor(highlights + 0.5)
	end
	return fields
end

---
-- The line of the cull's completion message about a target, or nil when the
-- cull kept the pick of every burst.
--
-- @param summary table|nil The `/v1/cull/grade` summary.
-- @return string|nil
--
function Util.cullSelectionLine(summary)
	local selection = type(summary) == "table" and summary.selection or nil
	if type(selection) ~= "table" then
		return nil
	end
	local chosen = tonumber(selection.selected_count) or 0
	local scenes = tonumber(selection.scene_count) or 0
	local highlights = type(selection.highlight_photo_ids) == "table" and #selection.highlight_photo_ids or 0
	local line = string.format(
		"Kept %d %s across %d %s; they are the picks.",
		chosen,
		chosen == 1 and "photo" or "photos",
		scenes,
		scenes == 1 and "scene" or "scenes"
	)
	if highlights > 0 then
		line = line
			.. string.format(" %d %s in the Highlights collection.", highlights, highlights == 1 and "is" or "are")
	end
	return line
end

---
-- The line of the cull's completion message about key people, or nil when
-- they were not asked for.
--
-- @param summary table|nil The `/v1/cull/grade` summary.
-- @return string|nil
--
function Util.cullKeyPeopleLine(summary)
	local key = type(summary) == "table" and summary.key_people or nil
	if type(key) ~= "table" then
		return nil
	end
	local named = type(key.named) == "table" and key.named or {}
	local unnamed = tonumber(key.unnamed) or 0
	local groups = tonumber(key.groups) or 0
	if #named == 0 and unnamed == 0 then
		return nil
	end
	local who = {}
	for _, name in ipairs(named) do
		table.insert(who, name)
	end
	if unnamed > 0 then
		table.insert(who, string.format("%d %s not named in People", unnamed, unnamed == 1 and "person" or "people"))
	end
	local list
	if #who == 1 then
		list = who[1]
	else
		list = table.concat(who, ", ", 1, #who - 1) .. " and " .. who[#who]
	end
	return string.format(
		"Key people: %s. %d %s judged by their faces.",
		list,
		groups,
		groups == 1 and "group was" or "groups were"
	)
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
-- The minimum aesthetic score a slider position stands for, nil for "off".
--
-- The slider is integral and runs in half-points so a step is meaningful:
-- 0 is off, and positions from 2 to 18 are 1.0 to 9.0 (the model's range).
-- Position 1 would be 0.5, below anything the model can say, so it is off too.
--
-- @param position number|nil Slider position, 0-18.
-- @return number|nil The score, or nil when the minimum is off.
--
function Util.minAestheticFromSlider(position)
	local n = tonumber(position)
	if n == nil or n < 2 then
		return nil
	end
	if n > 18 then
		n = 18
	end
	return n / 2
end

---
-- What the minimum-aesthetic slider shows beside it.
--
-- @param position number|nil Slider position, 0-18.
-- @return string "Off" or "7.5".
--
function Util.minAestheticLabel(position)
	local score = Util.minAestheticFromSlider(position)
	if score == nil then
		return "Off"
	end
	return string.format("%.1f", score)
end

---
-- The ranking options of a search, from what the dialog holds.
--
-- Pure so the rules are tested headless:
-- - without a search term there is nothing to be relevant to, so the order is
--   always the aesthetic score, whatever the popup says ("the best N");
-- - a minimum of "off" and a genre of "all" are simply not sent;
-- - `aestheticWeight` is only meaningful when combining.
--
-- @param ui table `{ hasTerm, sortBy, minAestheticPosition, genre }`
--   (`sortBy` "relevance"|"aesthetic"|"combined", `genre` "all" or a genre id).
-- @return table `{ sort, minAesthetic, genres, aestheticWeight }`, absent keys nil.
--
function Util.searchRankingOptions(ui)
	ui = ui or {}
	local sort = ui.sortBy
	if sort ~= "relevance" and sort ~= "aesthetic" and sort ~= "combined" then
		sort = ui.hasTerm and "relevance" or "aesthetic"
	end
	if not ui.hasTerm then
		sort = "aesthetic"
	end
	local options = { sort = sort }
	options.minAesthetic = Util.minAestheticFromSlider(ui.minAestheticPosition)
	if type(ui.genre) == "string" and ui.genre ~= "" and ui.genre ~= "all" then
		options.genres = { ui.genre }
	end
	if sort == "combined" then
		options.aestheticWeight = 0.5
	end
	return options
end

---
-- The name of the collection a search fills.
--
-- A search by term keeps its old name (`'term' @ time`); the ranking only adds
-- what is not the default, so a plain search reads as it always did. Without a
-- term it is "Best N", with the filters that shaped it.
--
-- @param args table `{ term, maxResults, sort, minAesthetic, genreLabel, time }`
--   (`time` already formatted).
-- @return string
--
function Util.searchCollectionName(args)
	local term = Util.trim(args.term or "")
	local parts = {}
	if term == "" then
		table.insert(parts, "Best " .. tostring(args.maxResults or ""))
	else
		table.insert(parts, "'" .. term .. "'")
		if args.sort == "aesthetic" then
			table.insert(parts, "by aesthetic")
		elseif args.sort == "combined" then
			table.insert(parts, "relevance + aesthetic")
		end
	end
	if args.minAesthetic then
		table.insert(parts, string.format("\226\137\165%.1f", args.minAesthetic))
	end
	if args.genreLabel and args.genreLabel ~= "" then
		table.insert(parts, args.genreLabel)
	end
	return table.concat(parts, " \194\183 ") .. " @ " .. tostring(args.time or "")
end

---
-- How hard to cull, as the factor the backend applies to the preset's reject
-- margin (`reject_margin_scale` on `/cull/grade`). The preset decides what a
-- good frame looks like; how many near-misses to keep is the photographer's
-- call and changes from job to job, so it is a dialog setting, not a preset.
--
-- Above 1 widens the margin (fewer reject candidates), below 1 narrows it.
-- The defect rules — blur, blink, occlusion — are not scaled: a blink is a
-- blink however gentle the cull.
Util.CULL_STRENGTH_SCALE = { gentle = 1.5, balanced = 1.0, strict = 0.6 }

---
-- @param strength string|nil "gentle", "balanced" or "strict".
-- @return number The margin scale; 1.0 for anything unknown.
--
function Util.cullRejectMarginScale(strength)
	return Util.CULL_STRENGTH_SCALE[strength] or 1.0
end

---
-- Star ratings written for a cull decision when the user asks for them.
-- Picks and alternates only: a reject candidate gets the reject flag, and a
-- star on a frame about to be deleted would only confuse the filter bar.
Util.CULL_RATING_BY_DECISION = { pick = 3, alternate = 2 }

---
-- Lightroom's colour label for a reject candidate that carried its group's
-- strongest moment ("look before deleting"). Purple is the label photographers
-- use least, so it is the one least likely to collide with their own system.
Util.CULL_STRONG_MOMENT_LABEL = "purple"

---
-- The culling decision the plugin stores for one ranked photo.
--
-- @param photoResult table One entry of `groups[].photos` from `/cull/grade`.
-- @return string "pick", "reject_candidate" or "alternate".
--
function Util.cullDecisionOf(photoResult)
	if type(photoResult) ~= "table" then
		return "alternate"
	end
	-- Under a target the picks are the photos chosen across the selection,
	-- including the only frame of a scene that is a reject candidate.
	if photoResult.selected ~= nil then
		if photoResult.selected then
			return "pick"
		elseif photoResult.reject_candidate then
			return "reject_candidate"
		end
		return "alternate"
	end
	if photoResult.winner then
		return "pick"
	elseif photoResult.reject_candidate then
		return "reject_candidate"
	end
	return "alternate"
end

---
-- The `cull_score` of every ranked photo, by photo ID.
--
-- @param groups table `groups` from `/cull/grade`.
-- @return table photoId -> number.
--
function Util.cullScoresById(groups)
	local scores = {}
	for _, group in ipairs(groups or {}) do
		for _, photoResult in ipairs(group.photos or {}) do
			local id = photoResult.photo_id
			if id then
				scores[id] = tonumber(photoResult.cull_score) or 0
			end
		end
	end
	return scores
end

---
-- Orders photo IDs by culling score so a result collection reads as a review
-- queue: picks best first, reject candidates worst first. Lightroom shows a
-- collection in the order its photos were added when its sort is Custom
-- Order, which is what makes this worth doing. Ties keep their input order.
--
-- @param ids table Array of photo IDs.
-- @param scores table photoId -> number, from `Util.cullScoresById`.
-- @param worstFirst boolean|nil Ascending by score when true.
-- @return table A new array.
--
function Util.cullSortByScore(ids, scores, worstFirst)
	local entries = {}
	for index, id in ipairs(ids or {}) do
		table.insert(entries, { id = id, score = (scores or {})[id] or 0, index = index })
	end
	table.sort(entries, function(a, b)
		if a.score ~= b.score then
			if worstFirst then
				return a.score < b.score
			end
			return a.score > b.score
		end
		return a.index < b.index
	end)
	local sorted = {}
	for _, entry in ipairs(entries) do
		table.insert(sorted, entry.id)
	end
	return sorted
end

---
-- Encodes what a cull wrote on a photo, for the `cullWritten` plugin field:
-- `flag=1 rating=3 label=purple`, fields the cull does not own left out.
-- Empty string when it owns nothing, so the field can be cleared.
--
-- @param written table { pickStatus = n?, rating = n?, colorNameForLabel = s? }
-- @return string
--
function Util.cullWrittenEncode(written)
	written = written or {}
	local parts = {}
	if type(written.pickStatus) == "number" and written.pickStatus ~= 0 then
		table.insert(parts, "flag=" .. tostring(written.pickStatus))
	end
	if type(written.rating) == "number" and written.rating > 0 then
		table.insert(parts, "rating=" .. tostring(written.rating))
	end
	if type(written.colorNameForLabel) == "string" and written.colorNameForLabel ~= "" then
		table.insert(parts, "label=" .. written.colorNameForLabel)
	end
	return table.concat(parts, " ")
end

---
-- Inverse of `Util.cullWrittenEncode`; anything unreadable decodes as nothing.
--
-- @param text string|nil
-- @return table { pickStatus = n?, rating = n?, colorNameForLabel = s? }
--
function Util.cullWrittenDecode(text)
	local written = {}
	if type(text) ~= "string" then
		return written
	end
	for key, value in text:gmatch("(%a+)=(%S+)") do
		if key == "flag" then
			written.pickStatus = tonumber(value)
		elseif key == "rating" then
			written.rating = tonumber(value)
		elseif key == "label" then
			written.colorNameForLabel = value
		end
	end
	return written
end

---
-- The decisions a culling style is learned from: each photo's flag and stars,
-- and whether they are the photographer's own (`own`) — anything that differs
-- from what the last cull wrote, including a cull's flag the photographer
-- took away. A cull's mark left as it was is not theirs.
--
-- @param current table photoId -> { pickStatus, rating, written }, as
--        `Util.cullCurrentMarks` returns it.
-- @return table Array of { photo_id, flag, rating, own }, by photo ID.
--
function Util.cullTasteLabels(current)
	local labels = {}
	for photoId, marks in pairs(current or {}) do
		local flag = tonumber(marks.pickStatus) or 0
		local rating = tonumber(marks.rating) or 0
		local wrote = type(marks.written) == "table" and marks.written or {}
		local own = flag ~= (tonumber(wrote.pickStatus) or 0) or rating ~= (tonumber(wrote.rating) or 0)
		table.insert(labels, { photo_id = photoId, flag = flag, rating = rating, own = own })
	end
	table.sort(labels, function(a, b)
		return a.photo_id < b.photo_id
	end)
	return labels
end

---
-- What a learned culling style is, in words: how many decisions it came from,
-- how often it agrees with the photographer against the default ranking, and
-- whether culling will use it.
--
-- @param model table|nil `{ pairs, groups, agreement, default_agreement, used }`.
-- @return string
--
function Util.cullingStyleSummary(model)
	if type(model) ~= "table" then
		return "No culling style has been learned yet."
	end
	local line = string.format(
		"Learned from %d decisions in %d bursts. It agrees with your own choices %d%% of the time; "
			.. "the default ranking %d%%.",
		tonumber(model.pairs) or 0,
		tonumber(model.groups) or 0,
		math.floor((tonumber(model.agreement) or 0) * 100 + 0.5),
		math.floor((tonumber(model.default_agreement) or 0) * 100 + 0.5)
	)
	if model.used then
		return line .. " Cull Similar Photos uses it when 'Use my culling style' is ticked."
	end
	return line
		.. " It does not agree with you more often than the default ranking, so culling will not use it. "
		.. "Learning from more shoots you culled yourself may change that."
end

---
-- What the catalog holds now for the photos a cull touched — flag, stars and
-- colour label — plus what the last cull wrote (`cullWritten`), by photo ID.
-- `Util.cullFlagPlan` compares the two to tell the cull's own marks from the
-- photographer's.
--
-- One batched read; falls back to per-photo reads if the batch call fails, as
-- `PhotoSelector` does, so a read error degrades to slower rather than to
-- "no flags applied".
-- Shared by the cull and 'Learn My Culling Style', which needs the same
-- tell between the cull's marks and the photographer's.
-- @return table photoId -> { pickStatus, rating, colorNameForLabel, written }
function Util.cullCurrentMarks(catalog, photoById)
	local photos = {}
	local idByPhoto = {}
	for photoId, photo in pairs(photoById) do
		table.insert(photos, photo)
		idByPhoto[photo] = photoId
	end
	local keys = { "pickStatus", "rating", "colorNameForLabel" }
	local current = {}
	local ok, batch = LrTasks.pcall(function()
		return catalog:batchGetRawMetadata(photos, keys)
	end)
	if ok and type(batch) == "table" then
		for photo, values in pairs(batch) do
			local photoId = idByPhoto[photo]
			if photoId and type(values) == "table" then
				current[photoId] = values
			end
		end
	else
		log:warn("batchGetRawMetadata failed before applying cull flags; reading per photo: " .. tostring(batch))
		for photoId, photo in pairs(photoById) do
			current[photoId] = {
				pickStatus = photo:getRawMetadata("pickStatus"),
				rating = photo:getRawMetadata("rating"),
				colorNameForLabel = photo:getRawMetadata("colorNameForLabel"),
			}
		end
	end
	-- What the last cull wrote. Read per photo with `noThrow`: a catalog that
	-- never saw this field (older plugin) simply has nothing recorded, which
	-- makes every existing mark the photographer's — the safe reading.
	for photoId, photo in pairs(photoById) do
		local okProp, written = LrTasks.pcall(function()
			return photo:getPropertyForPlugin(_PLUGIN, "cullWritten", nil, true)
		end)
		current[photoId] = current[photoId] or {}
		current[photoId].written = Util.cullWrittenDecode(okProp and written or nil)
	end
	return current
end

---
-- Decides which Lightroom flags, star ratings and colour labels a cull result
-- should write, photo by photo, and what it must leave alone.
--
-- Pure: it reads the backend result, what the catalog holds now, and what an
-- earlier cull wrote (`cullWritten`), and returns the writes for the task to
-- apply inside one undoable write-access block. Frames of a bracket, focus
-- stack or panorama (`keep_all`) are never touched — every one of them is
-- wanted.
--
-- Ownership is what makes a re-run safe. A mark equal to what the last cull
-- wrote is the cull's: it is refreshed to this run's decision, or cleared
-- when the decision no longer calls for it (an earlier pick that is now an
-- alternate loses its flag, an earlier "look before deleting" label goes).
-- Any other mark is the photographer's and is left alone and counted —
-- unless `overwriteUserMarks` is on, which is the explicit "re-cull from
-- scratch" and the only way a user flag is ever changed.
--
-- @param groups table `groups` from `/cull/grade`.
-- @param options table `flagPicks`, `flagRejects`, `rateByDecision`,
--        `labelStrongMoment`, `overwriteUserMarks` (booleans).
-- @param current table photoId -> { pickStatus = n, rating = n,
--        colorNameForLabel = s, written = table }; what the catalog holds now
--        and what the last cull wrote, decoded.
-- @return table plan: photoId -> { pickStatus = n?, rating = n|false?,
--         colorNameForLabel = s|false?, written = string }; `false` clears a
--         value, `written` is the new `cullWritten` field.
-- @return table counts: `picks`, `rejects`, `cleared`, `ratings`,
--         `ratingsCleared`, `labels`, `labelsCleared`, `keptFlags`,
--         `keptRatings`, `keptLabels` (the last three are the photographer's
--         own marks that were left alone).
--
function Util.cullFlagPlan(groups, options, current)
	options = options or {}
	current = current or {}
	local plan = {}
	local counts = {
		picks = 0,
		rejects = 0,
		cleared = 0,
		ratings = 0,
		ratingsCleared = 0,
		labels = 0,
		labelsCleared = 0,
		keptFlags = 0,
		keptRatings = 0,
		keptLabels = 0,
	}
	local overwrite = options.overwriteUserMarks == true
	local flagsOn = options.flagPicks or options.flagRejects

	local function isLabel(value)
		return type(value) == "string" and value ~= "" and value ~= "none" and value ~= "gray" and value ~= "grey"
	end

	for _, group in ipairs(groups or {}) do
		if group.keep_all ~= true then
			for _, photoResult in ipairs(group.photos or {}) do
				local id = photoResult.photo_id
				if id then
					local decision = Util.cullDecisionOf(photoResult)
					local now = current[id] or {}
					local wrote = now.written or {}
					local nowFlag = tonumber(now.pickStatus) or 0
					local nowRating = tonumber(now.rating) or 0
					local nowLabel = isLabel(now.colorNameForLabel) and now.colorNameForLabel or nil
					-- A mark is the cull's when it still reads what the cull wrote.
					local flagIsOurs = nowFlag ~= 0 and wrote.pickStatus == nowFlag
					local ratingIsOurs = nowRating > 0 and wrote.rating == nowRating
					local labelIsOurs = nowLabel ~= nil and wrote.colorNameForLabel == nowLabel
					local change = {}
					local written = {}

					-- Flags. `wantFlag` 0 means "no flag of ours here".
					local wantFlag = 0
					if decision == "pick" and options.flagPicks then
						wantFlag = 1
					elseif decision == "reject_candidate" and options.flagRejects then
						wantFlag = -1
					end
					if flagsOn then
						if wantFlag ~= 0 then
							if nowFlag == wantFlag then
								written.pickStatus = wantFlag
							elseif nowFlag == 0 or flagIsOurs or overwrite then
								change.pickStatus = wantFlag
								written.pickStatus = wantFlag
								if wantFlag == 1 then
									counts.picks = counts.picks + 1
								else
									counts.rejects = counts.rejects + 1
								end
							else
								counts.keptFlags = counts.keptFlags + 1
							end
						elseif nowFlag ~= 0 and (flagIsOurs or overwrite) then
							change.pickStatus = 0
							counts.cleared = counts.cleared + 1
						end
					elseif flagIsOurs then
						-- Flags switched off this run: an earlier cull's flag stays
						-- but is no longer tracked as ours.
						written.pickStatus = nil
					end

					-- Stars.
					local wantRating = options.rateByDecision and Util.CULL_RATING_BY_DECISION[decision] or nil
					if wantRating then
						if nowRating == wantRating then
							written.rating = wantRating
						elseif nowRating == 0 or ratingIsOurs or overwrite then
							change.rating = wantRating
							written.rating = wantRating
							counts.ratings = counts.ratings + 1
						else
							counts.keptRatings = counts.keptRatings + 1
						end
					elseif options.rateByDecision and ratingIsOurs then
						change.rating = false
						counts.ratingsCleared = counts.ratingsCleared + 1
					end

					-- "Look before deleting" label.
					local wantLabel = options.labelStrongMoment
						and decision == "reject_candidate"
						and Util.table_contains(photoResult.reason_codes or {}, "strong_moment_but_unusable")
					if wantLabel then
						if nowLabel == Util.CULL_STRONG_MOMENT_LABEL then
							written.colorNameForLabel = nowLabel
						elseif nowLabel == nil or labelIsOurs or overwrite then
							change.colorNameForLabel = Util.CULL_STRONG_MOMENT_LABEL
							written.colorNameForLabel = Util.CULL_STRONG_MOMENT_LABEL
							counts.labels = counts.labels + 1
						else
							counts.keptLabels = counts.keptLabels + 1
						end
					elseif options.labelStrongMoment and labelIsOurs then
						change.colorNameForLabel = false
						counts.labelsCleared = counts.labelsCleared + 1
					end

					-- Record ownership whenever it changed, including to nothing.
					local encoded = Util.cullWrittenEncode(written)
					local before = Util.cullWrittenEncode(wrote)
					if encoded ~= before then
						change.written = encoded
					end
					if next(change) ~= nil then
						plan[id] = change
					end
				end
			end
		end
	end
	return plan, counts
end

---
-- The lines the completion dialog adds for what `Util.cullFlagPlan` wrote and
-- what it left alone. Empty when nothing was asked for.
--
-- @param counts table Second return of `Util.cullFlagPlan`.
-- @return table Array of strings.
--
function Util.cullFlagSummaryLines(counts)
	counts = counts or {}
	local lines = {}
	local wrote = {}
	if (counts.picks or 0) > 0 then
		table.insert(wrote, tostring(counts.picks) .. " flagged as picks")
	end
	if (counts.rejects or 0) > 0 then
		table.insert(wrote, tostring(counts.rejects) .. " flagged as rejected")
	end
	if (counts.cleared or 0) > 0 then
		table.insert(wrote, tostring(counts.cleared) .. " unflagged")
	end
	if (counts.ratings or 0) > 0 then
		table.insert(wrote, tostring(counts.ratings) .. " star ratings set")
	end
	if (counts.labels or 0) > 0 then
		table.insert(wrote, tostring(counts.labels) .. " purple 'look before deleting' labels")
	end
	if (counts.ratingsCleared or 0) > 0 then
		table.insert(wrote, tostring(counts.ratingsCleared) .. " earlier star ratings removed")
	end
	if (counts.labelsCleared or 0) > 0 then
		table.insert(wrote, tostring(counts.labelsCleared) .. " earlier labels removed")
	end
	if #wrote > 0 then
		table.insert(lines, "Lightroom: " .. table.concat(wrote, ", ") .. ". Undo with Cmd/Ctrl+Z.")
	end
	local kept = {}
	if (counts.keptFlags or 0) > 0 then
		table.insert(kept, tostring(counts.keptFlags) .. " flags")
	end
	if (counts.keptRatings or 0) > 0 then
		table.insert(kept, tostring(counts.keptRatings) .. " ratings")
	end
	if (counts.keptLabels or 0) > 0 then
		table.insert(kept, tostring(counts.keptLabels) .. " labels")
	end
	if #kept > 0 then
		table.insert(lines, "Left alone because you set them yourself: " .. table.concat(kept, ", ") .. ".")
	end
	return lines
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

---
-- One paragraph for the Plug-in Manager about the face recognizer, from
-- GET /v1/faces/recognizer.
-- @param state table The backend's answer.
-- @return string
--
function Util.faceRecognizerSummary(state)
	if type(state) ~= "table" or type(state.recognizers) ~= "table" then
		return "Unknown: the backend did not say which face recognizer it uses."
	end
	local active
	for _, r in ipairs(state.recognizers) do
		if r.id == state.active then
			active = r
		end
	end
	if not active then
		return "Unknown: the backend did not say which face recognizer it uses."
	end
	local text = "In use: " .. tostring(active.name) .. ". " .. tostring(active.description or "")
	if type(state.warnings) == "table" and state.warnings[1] then
		text = text .. "\n" .. tostring(state.warnings[1])
	end
	return text
end

---
-- Whether a virtual copy Lightroom just created is a copy of `source`.
--
-- `catalog:createVirtualCopies()` copies the selection, and the new copy always
-- belongs to a *master* photo: copying a master gives a copy whose
-- `masterPhoto` is that master, but copying a virtual copy gives a copy whose
-- `masterPhoto` is the master the source copy belongs to (it carries the source
-- copy's settings). Comparing the new copy's master with `source` alone
-- therefore rejects every virtual copy as "a different photo".
--
-- Pure: takes the raw metadata values rather than LrPhoto objects, so it can be
-- tested headless. It never accepts a copy of a *different* master, but for a
-- virtual-copy source it accepts a copy made from any photo under the same
-- master (the master itself or a sibling copy): all of them share the image
-- file, only their settings differ. The caller therefore checks, inside the
-- write gate and right before copying, that `source` alone is selected.
--
-- @param copyMaster any `masterPhoto` of the new copy.
-- @param source any The photo that was selected and copied.
-- @param sourceIsVirtualCopy boolean|nil `isVirtualCopy` of `source`.
-- @param sourceMaster any|nil `masterPhoto` of `source` (only read for a virtual copy).
-- @return boolean
--
function Util.isVirtualCopyOf(copyMaster, source, sourceIsVirtualCopy, sourceMaster)
	if copyMaster == nil or source == nil then
		return false
	end
	if sourceIsVirtualCopy then
		return sourceMaster ~= nil and copyMaster == sourceMaster
	end
	return copyMaster == source
end

-- `catalog:createVirtualCopies` copies whatever is *selected* — it takes no
-- photo argument — so the photo has to be selected first, and the selection has
-- to be verified before anything is created. A photo that is not in the current
-- source cannot be selected, and copying whatever was selected instead would be
-- much worse than not copying at all.
--
-- Selecting works without a write gate (`focusPhotoInDevelop` in
-- `DevelopEditManager` does the same); only creating the copy needs one. The
-- switch to All Photographs is the same fallback that function uses, for the
-- same reason: the scope may reach outside the folder or collection on screen.
local function isOnlySelected(catalog, photo)
	local selected = catalog:getTargetPhotos()
	return type(selected) == "table" and #selected == 1 and selected[1] == photo
end

local function selectOnly(catalog, photo)
	local ok = LrTasks.pcall(function()
		catalog:setSelectedPhotos(photo, { photo })
	end)
	if not ok then
		return false
	end
	return isOnlySelected(catalog, photo)
end

local function localIdOf(photo)
	return photo and tostring(photo.localIdentifier) or "nil"
end

-- `strayCount` is how many copies Lightroom may already have created before
-- the failure was detected: the SDK cannot delete a photo, so those copies stay
-- in the catalog and the user has to be told to remove them.
---
-- Creates one virtual copy of `photo` and returns it, verified to be a copy of
-- that photo. Selects the photo in Lightroom first (and may switch the source
-- to All Photographs to do so); Lightroom leaves the new copy selected.
-- @param photo LrPhoto a master or a virtual copy
-- @param copyName string the copy's name in Lightroom
-- @param undoName string the name of the undo step
-- @return LrPhoto|nil the copy
-- @return string|nil the error
-- @return number how many copies Lightroom may have created despite the error
--
function Util.createVirtualCopy(photo, copyName, undoName)
	local catalog = LrApplication.activeCatalog()

	if not selectOnly(catalog, photo) then
		local switched = LrTasks.pcall(function()
			catalog:setActiveSources({ catalog.kAllPhotos })
			LrTasks.sleep(0.2)
		end)
		if not switched or not selectOnly(catalog, photo) then
			return nil, "the photo could not be selected in Lightroom", 0
		end
	end

	local copies
	local selectionChanged = false
	local ok, err = LrTasks.pcall(function()
		catalog:withWriteAccessDo(undoName, function()
			-- Waiting for write access can take up to the gate's timeout,
			-- and the user may click in the grid meanwhile. The copy is
			-- made from whatever is selected *now*, so check again here.
			if not isOnlySelected(catalog, photo) then
				selectionChanged = true
				return
			end
			copies = catalog:createVirtualCopies(copyName)
		end, Defaults.catalogWriteAccessOptions)
	end)
	if not ok then
		return nil, tostring(err), type(copies) == "table" and #copies or 0
	end
	if selectionChanged then
		return nil, "the selection in Lightroom changed before the copy could be made", 0
	end
	if type(copies) ~= "table" or #copies ~= 1 then
		return nil, "Lightroom did not return exactly one virtual copy", type(copies) == "table" and #copies or 0
	end
	-- A copy of a virtual copy belongs to that copy's master, not to the copy.
	local isVirtualCopy = photo:getRawMetadata("isVirtualCopy")
	local sourceMaster = isVirtualCopy and photo:getRawMetadata("masterPhoto") or nil
	local copyMaster = copies[1]:getRawMetadata("masterPhoto")
	if not Util.isVirtualCopyOf(copyMaster, photo, isVirtualCopy, sourceMaster) then
		-- Catalog-local ids only, so a failure can be diagnosed from the log.
		log:error(
			"Virtual copy check failed: source="
				.. localIdOf(photo)
				.. " isVirtualCopy="
				.. tostring(isVirtualCopy)
				.. " sourceMaster="
				.. localIdOf(sourceMaster)
				.. " copyMaster="
				.. localIdOf(copyMaster)
		)
		return nil, "Lightroom copied a different photo than the one selected", 1
	end
	return copies[1], nil, 0
end

return Util
