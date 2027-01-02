-- Photos: their location, EXIF, the people tagged on them, and the stable photo ID.
-- Part of Util; what every file needs is in Util.lua.

local DEFAULT_PARTIAL_HASH_WINDOW_BYTES = 4 * 1024 * 1024

local STABLE_ID_ALGO = "stable_meta_v1"

local LEGACY_HASH_ALGO = "md5_partial"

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
			local cleaned = Util.trim(value)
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
		local cleaned = Util.trim(value)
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
		or (record.algorithm ~= STABLE_ID_ALGO and record.algorithm ~= LEGACY_HASH_ALGO)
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
--
function Util.indexCachedPhotoIds(catalog, photos, onProgress)
	local byId, uncached = {}, {}
	local raw = catalog:batchGetRawMetadata(photos, { "uuid", "isVirtualCopy" })
	for index, photo in ipairs(photos) do
		local uuid = raw[photo] and raw[photo].uuid
		local ok, record = false, nil
		if not Util.nilOrEmpty(uuid) then
			ok, record = LrTasks.pcall(readPhotoIdentity, catalog, PHOTO_ID_CACHE_PREFIX .. uuid)
		end
		if ok and record then
			-- A virtual copy has its master's ID: the ID means the master.
			if byId[record.id] == nil or not raw[photo].isVirtualCopy then
				byId[record.id] = photo
			end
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
	return byId, uncached
end

local function photoIdentityIsCurrent(record, attributes)
	if not record then
		return false
	end
	if record.algorithm == STABLE_ID_ALGO then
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

-- How many identity records one catalog write gate saves. Resolving a whole
-- catalog used to open one gate per photo (#506): ~100k write transactions on
-- a large catalog, each one a chance to collide with Lightroom's own writes.
Util.PHOTO_IDENTITY_WRITE_CHUNK = 500

-- The pre-#398 identity a photo carries in its own plug-in fields, or nil.
-- Read-only legacy input. Lightroom throws "Attempt to access property ... not
-- declared" when the plug-in's metadata fields are not registered — after the
-- plug-in was disabled and enabled again without a restart — and a photo then
-- reads as one without a legacy ID (#506): a new install has none, and an
-- older one was moved into the catalog record the first time it was resolved.
-- Any other failure is an error.
-- @return table|nil legacy record
-- @return string|nil error
local function readLegacyPhotoIdentity(photo)
	local ok, legacyOrErr = LrTasks.pcall(function()
		local legacyId = photo:getPropertyForPlugin(_PLUGIN, "globalPhotoId")
		if Util.nilOrEmpty(legacyId) then
			return nil
		end
		return {
			id = legacyId,
			algorithm = photo:getPropertyForPlugin(_PLUGIN, "globalPhotoIdAlgorithm"),
			fileSize = photo:getPropertyForPlugin(_PLUGIN, "globalPhotoIdFileSize"),
			fileModificationDate = photo:getPropertyForPlugin(_PLUGIN, "globalPhotoIdFileModificationDate"),
		}
	end)
	if ok then
		return legacyOrErr, nil
	end
	if tostring(legacyOrErr):find("not declared", 1, true) then
		log:warn(
			"Legacy photo ID fields are not registered; treating the photo as having none: " .. tostring(legacyOrErr)
		)
		return nil, nil
	end
	return nil, "Could not read the photo's legacy ID: " .. tostring(legacyOrErr)
end

-- Works out a photo's backend ID without writing anything.
-- @return table|nil { catalog, key, record, initialId, attributes, save }; `save`
--   is true when the record is new or changed and must be stored before its
--   ID may be used
-- @return string|nil error
local function resolvePhotoIdentity(photo, options)
	if not photo then
		return nil, "Photo is nil"
	end
	local catalog = photo.catalog or LrApplication.activeCatalog()
	local uuid = photo:getRawMetadata("uuid")
	if not catalog or Util.nilOrEmpty(uuid) then
		return nil, "A catalog and photo UUID are required to preserve the photo identity"
	end
	local entry = { catalog = catalog, key = PHOTO_ID_CACHE_PREFIX .. uuid, save = false }
	local ok, record = LrTasks.pcall(readPhotoIdentity, catalog, entry.key)
	if not ok then
		return nil, "Could not read photo identity: " .. tostring(record)
	end
	entry.initialId = record and record.id
	entry.record = record
	-- Stable IDs need no disk access, including when the original is offline.
	if not options.forceRecompute and record and record.algorithm == STABLE_ID_ALGO then
		return entry, nil
	end

	local originalFilePath = photo:getRawMetadata("path")
	local attributes = getFileAttributes(originalFilePath)
	entry.attributes = attributes
	if not options.forceRecompute then
		if photoIdentityIsCurrent(record, attributes) then
			return entry, nil
		end
		-- Only consult the old photo cache when no catalog record exists. A
		-- recomputed catalog ID must never be replaced by stale photo metadata.
		if not record then
			local legacy, legacyErr = readLegacyPhotoIdentity(photo)
			if legacyErr then
				return nil, legacyErr
			end
			if photoIdentityIsCurrent(legacy, attributes) then
				record = legacy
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
	entry.record = record
	entry.save = true
	return entry, nil
end

-- Stores resolved identities of one catalog, all in one write gate.
-- @return boolean saved
-- @return string|nil error
local function savePhotoIdentities(catalog, entries, options)
	local saved, saveErr = Util.privateCatalogWrite(catalog, function()
		for _, entry in ipairs(entries) do
			local current = readPhotoIdentity(catalog, entry.key)
			-- Another task may have resolved this photo while write access yielded.
			if
				not options.forceRecompute
				and current
				and current.id ~= entry.initialId
				and photoIdentityIsCurrent(current, entry.attributes)
			then
				entry.record = current
			else
				catalog:setPropertyForPlugin(_PLUGIN, entry.key, JSON:encode(entry.record))
			end
		end
	end, options.insideWriteAccess)
	if not saved then
		return false, "Could not save photo identity. Check catalog write access and retry: " .. tostring(saveErr)
	end
	return true, nil
end

--- Resolves the backend IDs of many photos without writing any photo metadata,
--- including on a cache miss or forceRecompute. Existing photo properties are
--- read-only legacy input; new and migrated identities are stored in catalog
--- plugin properties, `Util.PHOTO_IDENTITY_WRITE_CHUNK` per write gate.
---
--- No ID is returned until it is durable: otherwise a rename or restart after
--- a failed write could orphan backend data. So the result is all or nothing.
--- @param photos table LrPhoto list
--- @param options table|nil { forceRecompute, windowBytes, insideWriteAccess
---   (the caller holds a write gate; see Util.privateCatalogWrite),
---   isCanceled = function, onProgress = function(done, total) }
--- @return table|nil IDs in the order of `photos`
--- @return string|nil error ("canceled" when canceled)
function Util.getGlobalPhotoIdsForPhotos(photos, options)
	options = options or {}
	local ids, pending = {}, {}
	local chunkSize = options.chunkSize or Util.PHOTO_IDENTITY_WRITE_CHUNK
	local function flush()
		if #pending == 0 then
			return true, nil
		end
		local saved, saveErr = savePhotoIdentities(pending[1].catalog, pending, options)
		if not saved then
			return false, saveErr
		end
		for _, entry in ipairs(pending) do
			ids[entry.index] = entry.record.id
		end
		pending = {}
		return true, nil
	end
	local total = #photos
	for index, photo in ipairs(photos) do
		if options.isCanceled and options.isCanceled() then
			return nil, "canceled"
		end
		local entry, err = resolvePhotoIdentity(photo, options)
		if not entry then
			return nil, err
		end
		if entry.save then
			-- One gate writes to one catalog.
			if #pending > 0 and pending[1].catalog ~= entry.catalog then
				local flushed, flushErr = flush()
				if not flushed then
					return nil, flushErr
				end
			end
			entry.index = index
			pending[#pending + 1] = entry
			if #pending >= chunkSize then
				local flushed, flushErr = flush()
				if not flushed then
					return nil, flushErr
				end
			end
		else
			ids[index] = entry.record.id
		end
		if index % 100 == 0 or index == total then
			if options.onProgress then
				options.onProgress(index, total)
			end
			LrTasks.yield()
		end
	end
	local flushed, flushErr = flush()
	if not flushed then
		return nil, flushErr
	end
	return ids, nil
end

--- One photo's backend ID; see Util.getGlobalPhotoIdsForPhotos.
function Util.getGlobalPhotoIdForPhoto(photo, options)
	if not photo then
		return nil, "Photo is nil"
	end
	local ids, err = Util.getGlobalPhotoIdsForPhotos({ photo }, options)
	if not ids then
		return nil, err
	end
	return ids[1], nil
end

---
-- Adds a photo to the "Rejected AI Descriptions" collection (under set "LrGeniusAI").
-- Finds or creates the set and collection by name, then adds the photo.
-- @param photo LrPhoto
-- @param writeOptions optional; e.g. Defaults.catalogWriteAccessOptions
-- @return boolean true when the photo is in the collection, or false and why
--         not. The user pressed Discard expecting to find the photo there, so
--         callers report a failure instead of leaving it to the log.
--
function Util.addPhotoToRejectedDescriptionsCollection(photo, writeOptions)
	if not photo then
		return false, "the photo is no longer in the catalog"
	end
	local busy = "the catalog was busy and the write timed out"
	writeOptions = writeOptions or { timeout = 60 }
	local catalog = LrApplication.activeCatalog()
	local setName = LOC("$$$/LrGeniusAI/Rejected/CollectionSetName=LrGeniusAI")
	local collName = LOC("$$$/LrGeniusAI/Rejected/CollectionName=Rejected AI Descriptions")

	-- Creating a collection (or collection set) and then immediately reading/using
	-- it in the same withWriteAccessDo call can fail with a "can't get collection
	-- info" error because the object isn't fully committed until the write-access
	-- block exits. Use separate blocks, matching the pattern used elsewhere
	-- (FindSimilarFaces.lua, TaskFindSimilarImages.lua, TaskPeople.lua, TaskSemanticSearch.lua).
	local collectionSet
	local setWrite = catalog:withWriteAccessDo(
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
	if setWrite == "aborted" then
		return false, busy
	end
	if not collectionSet then
		log:error("Util.addPhotoToRejectedDescriptionsCollection: could not create/find collection set")
		return false, 'Lightroom did not create the "' .. setName .. '" collection set'
	end

	local collection
	local collectionWrite = catalog:withWriteAccessDo(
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
	if collectionWrite == "aborted" then
		return false, busy
	end
	if not collection then
		log:error("Util.addPhotoToRejectedDescriptionsCollection: could not create/find collection")
		return false, 'Lightroom did not create the "' .. collName .. '" collection'
	end

	local addWrite = catalog:withWriteAccessDo(
		LOC("$$$/LrGeniusAI/Rejected/AddToCollection=Add to Rejected AI Descriptions"),
		function()
			collection:addPhotos({ photo })
		end,
		writeOptions
	)
	if addWrite == "aborted" then
		return false, busy
	end
	return true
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
