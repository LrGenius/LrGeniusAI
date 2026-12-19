PhotoSelector = {}

---
-- Drops videos from a photo list.
--
-- `isVideo` is read for the whole list in one catalog call. Asking each photo
-- on its own is a separate trip into the catalog per photo, and for the "all"
-- scope that runs over the entire catalog before the caller has put a progress
-- scope on screen — so a large catalog looks for minutes like the plugin did
-- nothing at all.
--
-- Falls back to the per-photo read if the batch call is unavailable or throws,
-- because getting this wrong means videos reach a backend that rejects them.
--
local function filterPhotos(catalog, photos)
	if not photos then
		return {}
	end

	local batch
	if catalog then
		local ok, result = LrTasks.pcall(function()
			return catalog:batchGetRawMetadata(photos, { "isVideo" })
		end)
		if ok then
			batch = result
		else
			log:warn("batchGetRawMetadata failed; falling back to per-photo reads: " .. tostring(result))
		end
	end

	local filteredPhotos = {}
	for _, photo in ipairs(photos) do
		local entry = batch and batch[photo]
		local isVideo
		if entry ~= nil then
			isVideo = entry.isVideo
		else
			isVideo = photo:getRawMetadata("isVideo")
		end
		if not isVideo then
			table.insert(filteredPhotos, photo)
		end
	end
	return filteredPhotos
end

---
-- @param scope string 'selected'|'view'|'all'|'missing'
-- @param taskOptions table|boolean|nil For scope 'missing': task options table
--   { enableEmbeddings, enableMetadata, enableFaces, enableSpecies, regenerateMetadata }
--   to check backend for unprocessed photos, plus textFields and importFirst to look for photos with only some
--   text (see SearchIndexAPI.getMissingPhotosFromIndex). Or boolean for legacy (requireEmbeddings).
--   Nil/omitted = legacy true (photos not in index with embeddings).
-- @param lookupProgressScope LrProgressScope|nil For scope 'missing': optional progress for lookup (may be the task's main scope).
-- @return table|nil photos, string|nil status, table|nil for scope 'missing' with textFields: { gaps, photos, noText }
--
function PhotoSelector.getPhotosInScope(scope, taskOptions, lookupProgressScope)
	local catalog = LrApplication.activeCatalog()
	local photosToProcess = {}
	local status = "ok"
	local partial

	if scope == "selected" then
		photosToProcess = filterPhotos(catalog, catalog:getTargetPhotos())
	elseif scope == "view" then
		local sources = catalog:getActiveSources()
		if not sources or #sources == 0 then
			return nil, "No active source"
		end
		local addedPhotos = {}

		-- Sources Lightroom can be showing but nothing here can read: a
		-- collection set, or a view with no photo list behind it. They are
		-- collected as they turn up and reported once after the loop, because
		-- the user picked the thing that got skipped — a log line is not a
		-- report (#375).
		local unsupported = {}
		local seenUnsupported = {}
		local function noteUnsupported(label)
			log:warn("PhotoSelector: skipping unsupported source: " .. label)
			if not seenUnsupported[label] then
				seenUnsupported[label] = true
				table.insert(unsupported, label)
			end
		end

		for _, source in ipairs(sources) do
			if type(source) == "string" then
				if source == "kAllPhotos" then
					photosToProcess = filterPhotos(catalog, catalog:getAllPhotos())
					break -- No need to process other sources
				elseif source == "kPreviousImport" then
					local previousImport = filterPhotos(catalog, catalog:getPreviousImport())
					if previousImport then
						for _, photo in ipairs(previousImport) do
							local photoId = photo:getRawMetadata("uuid")
							if not addedPhotos[photoId] then
								table.insert(photosToProcess, photo)
								addedPhotos[photoId] = true
							end
						end
					end
				else
					noteUnsupported(source)
				end
			elseif
				source
				and (
					source:type() == "LrCollection"
					or source:type() == "LrFolder"
					or source:type() == "LrPublishedCollection"
				)
			then
				local photos = filterPhotos(catalog, source:getPhotos())
				for _, photo in ipairs(photos) do
					local photoId = photo:getRawMetadata("uuid")
					if not addedPhotos[photoId] then
						table.insert(photosToProcess, photo)
						addedPhotos[photoId] = true
					end
				end
			elseif source and (source:type() == "LrCollectionSet" or source:type() == "LrPublishedCollectionSet") then
				noteUnsupported("Collection Sets")
			else
				if source and source.type then
					noteUnsupported(source:type())
				else
					noteUnsupported(type(source))
				end
			end
		end

		if #unsupported > 0 then
			LrDialogs.message(
				"Some Sources Were Skipped",
				"These cannot be used as a source, so nothing was taken from them:\n\n"
					.. table.concat(unsupported, "\n")
					.. "\n\nPlease select individual collections instead.",
				"warning"
			)
		end

		if #photosToProcess == 0 then
			return nil, "Invalid view"
		end
	elseif scope == "all" then
		photosToProcess = filterPhotos(catalog, catalog:getAllPhotos())
	elseif scope == "missing" then
		local success
		success, photosToProcess, partial = SearchIndexAPI.getMissingPhotosFromIndex(taskOptions, lookupProgressScope)
		status = success and "ok" or "indexerror"
	end

	return photosToProcess, status, partial
end

return PhotoSelector
