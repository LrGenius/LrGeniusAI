-- The catalog and its photos as the backend knows them: the catalog ID every
-- request is scoped by, the one-time catalog migrations behind it, the IDs of
-- photos, and the index cleanup.
-- Part of SearchIndexAPI; the request code it uses is in APISearchIndex.lua.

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
-- No new try before this time. Every request asks for the catalog's ID and so
-- starts what is pending: without a pause, a claim that failed or was canceled
-- would start over, and make its caller wait, on every single request.
local _migrationRetryAt = 0
local MIGRATION_RETRY_PAUSE_SECONDS = 15 * 60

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
	if _migrationTaskRunning or LrDate.currentTime() < _migrationRetryAt then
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
		_migrationRetryAt = LrDate.currentTime() + MIGRATION_RETRY_PAUSE_SECONDS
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
					_migrationRetryAt = 0
					log:info("Catalog DB migration completed: " .. tostring(m.id))
					if userMessage and userMessage ~= "" then
						LrDialogs.message(
							LOC("$$$/LrGeniusAI/PluginInfo/ClaimPhotosTitle=Claim photos"),
							userMessage,
							"info"
						)
					end
				else
					_migrationRetryAt = LrDate.currentTime() + MIGRATION_RETRY_PAUSE_SECONDS
					log:warn("Catalog DB migration failed: " .. tostring(m.id) .. " - " .. tostring(err))
					if m.id == "claim_photos_v1" then
						LrDialogs.message(
							LOC("$$$/LrGeniusAI/PluginInfo/ClaimPhotosFailed=Claim photos failed"),
							tostring(err or LOC("$$$/LrGeniusAI/common/UnknownError=Unknown error"))
								.. "\n\n"
								.. LOC(
									"$$$/LrGeniusAI/SearchIndexAPI/ClaimPhotosRetryHint=You can try again from Plug-in Manager → LrGeniusAI → Advanced: LrGeniusAI service → Claim photos for this catalog."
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
			_migrationRetryAt = LrDate.currentTime() + MIGRATION_RETRY_PAUSE_SECONDS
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
		elseif sawInProgress or not _migrationTaskRunning then
			-- Nothing runs: it failed, or it could not be started.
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

--- This catalog's ID as the backend scopes its data by it, or nil.
function SearchIndexAPI.catalogIdForRequests()
	return getCatalogId()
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
	local result, err, status, errorBody = SearchIndexAPI._request("POST", SearchIndexAPI.url("SYNC_CLEANUP"), {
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
		local result, err = SearchIndexAPI._request("POST", SearchIndexAPI.url("SYNC_CLAIM"), {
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
