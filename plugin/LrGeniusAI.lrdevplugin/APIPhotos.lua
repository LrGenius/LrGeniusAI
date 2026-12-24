-- What the index holds about single photos: which are indexed, which still
-- need processing, their stored data and previews, and removing them.
-- Part of SearchIndexAPI; the request code it uses is in APISearchIndex.lua.

function SearchIndexAPI.getAllIndexedPhotoIds(requireEmbeddings)
	local url = SearchIndexAPI.url("GET_IDS")
	local params = {}
	if requireEmbeddings then
		params.has_embedding = "true"
	end
	local cid = SearchIndexAPI.catalogIdForRequests()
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
	return SearchIndexAPI._request("GET", url)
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
--     generated_fields = { "title", ... },  -- what the last metadata run generated
--   }
--
function SearchIndexAPI.getPhotoData(photoId)
	if not photoId then
		log:error("getPhotoData: photo_id is required")
		return nil
	end

	local url = SearchIndexAPI.url("GET_PHOTO_DATA")
	local body = { photo_id = photoId }
	local cid = SearchIndexAPI.catalogIdForRequests()
	if cid then
		body.catalog_id = cid
	end

	log:trace("Retrieving photo data for photo_id: " .. photoId)

	local result, err = SearchIndexAPI._request("POST", url, body)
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

	local result, err = SearchIndexAPI._request("POST", SearchIndexAPI.url("CHECK_UNPROCESSED"), body, 120)
	if err then
		log:error("checkUnprocessedPhotoIds failed: " .. tostring(err))
		return nil, err
	end
	return (result and result.photo_ids) or {}, nil
end

---
-- Which photos the index has some text for but not all of `fields`.
-- @param photoIds table Array of photo_ids.
-- @param fields table Array of "title", "caption", "alt_text", "keywords".
-- @return table|nil { gaps = photo_id -> missing fields, noText = photo_id -> true }
-- @return string|nil error
--
function SearchIndexAPI.checkTextGaps(photoIds, fields)
	local body = {
		photo_ids = photoIds,
		tasks = { "metadata" },
		text_fields = fields,
		regenerate_metadata = false,
		catalog_id = SearchIndexAPI.catalogIdForRequests(),
	}
	local result, err = SearchIndexAPI._request("POST", SearchIndexAPI.url("CHECK_UNPROCESSED"), body)
	if err or type(result) ~= "table" then
		err = err or "the backend gave no answer"
		log:error("checkTextGaps failed: " .. tostring(err))
		return nil, err
	end
	-- A backend that cannot fill gaps reports none, so nothing is offered.
	local noText = {}
	for _, id in ipairs(result.no_text or {}) do
		noText[id] = true
	end
	return { gaps = result.text_gaps or {}, noText = noText }
end

---
-- Gets photos that need processing for "New or unprocessed photos" scope.
-- When taskOptions is provided, uses backend to check which photos lack the selected tasks' data.
-- When taskOptions is nil, falls back to legacy behavior: photos not in index (with embeddings).
-- @param taskOptions table|nil { enableEmbeddings, enableMetadata, enableFaces, enableSpecies, regenerateMetadata,
--        textFields, importFirst, customFields, wantsText }. With customFields, photos that lack a valid answer to one
--        of them need processing too, and without wantsText only those do. With textFields, photos that have some text but not all of these fields are
--        looked up as well (see TextGaps.find).
-- @param lookupProgressScope LrProgressScope|nil Optional progress for "looking up which photos need processing".
-- @return boolean success, table photosToProcess, table|nil { gaps, photos, noText }: the photos that have only some
--         text, photosToProcess together with them, and the IDs without any text (TextGaps.find). The first are not in photosToProcess unless another
--         task needs them, because filling them is for the user to decide.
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

		local photoIds, idErr = SearchIndexAPI.getPhotoIdsForPhotos(allPhotos, {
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
		if taskOptions.enableMetadata and taskOptions.customFields and #taskOptions.customFields > 0 then
			body.custom_fields = taskOptions.customFields
			if not taskOptions.wantsText then
				-- Empty, not absent: a photo without text is then not unprocessed.
				body.text_fields = {}
			end
		end
		local checkCid = SearchIndexAPI.catalogIdForRequests()
		if checkCid then
			body.catalog_id = checkCid
		end
		local result, err = SearchIndexAPI._request("POST", SearchIndexAPI.url("CHECK_UNPROCESSED"), body)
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

		local partial
		if taskOptions.textFields and #taskOptions.textFields > 0 then
			if lookupProgressScope then
				lookupProgressScope:setCaption("Looking for photos with only some text...")
			end
			local gaps, gapErr, noText = TextGaps.find(allPhotos, photoIds, taskOptions.textFields, {
				importFirst = taskOptions.importFirst,
				isCanceled = function()
					return lookupProgressScope ~= nil and lookupProgressScope:isCanceled()
				end,
			})
			if not gaps then
				if gapErr ~= "canceled" then
					ErrorHandler.handleError("Could not check which photos lack some text", tostring(gapErr))
				end
				return false, {}
			end
			partial = {
				gaps = gaps,
				photos = TextGaps.merge(allPhotos, photosToProcess, gaps),
				noText = noText,
			}
		end
		return true, photosToProcess, partial
	end

	-- Legacy: photos not in index (optionally requiring real embeddings)
	local requireEmbeddings = (taskOptions == true)
	local indexedPhotoIds, err = SearchIndexAPI.getAllIndexedPhotoIds(requireEmbeddings)
	if err then
		ErrorHandler.handleError("Failed to retrieve indexed photos", err)
		return false, {}
	end

	local photoIds, idErr = SearchIndexAPI.getPhotoIdsForPhotos(allPhotos)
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

function SearchIndexAPI.removePhotoId(photoId)
	local url = SearchIndexAPI.url("REMOVE")
	local body = { photo_id = photoId }
	log:trace("Removing photo_id: " .. photoId)

	local _, err = SearchIndexAPI._request("POST", url, body)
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
--- Removes AI-generated data from the index; the photo stays indexed.
--- @param photoId string
--- @param fields table|nil Only these: "title", "caption", "alt_text",
---   "keywords", "species", "custom_fields" (the last run's answers give way to
---   the ones before). Nil removes all of it.
--- @return boolean success
function SearchIndexAPI.removePhotoMetadata(photoId, fields)
	if fields and #fields == 0 then
		return true
	end
	local url = SearchIndexAPI.url("REMOVE_METADATA")
	local body = { photo_id = photoId, fields = fields }
	log:trace("Removing metadata for photo_id: " .. photoId)

	local _, err = SearchIndexAPI._request("POST", url, body)
	if not err then
		return true
	else
		ErrorHandler.handleError("Remove metadata failed", err)
		return false
	end
end

---
-- Which indexed photos have no preview for the browser search page.
-- @param photoIds table|nil Only these photo ids (the selection); nil asks for
--   every indexed photo of this catalog.
-- @return table|nil { photo_ids = {...}, indexed = n, missing = n }, string|nil error
---
function SearchIndexAPI.getPhotosMissingThumbnails(photoIds)
	local body = { catalog_id = SearchIndexAPI.catalogIdForRequests() }
	if photoIds ~= nil then
		body.photo_ids = photoIds
	end
	local response, err = SearchIndexAPI._request("POST", SearchIndexAPI.url("THUMBNAILS_MISSING"), body, 300)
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
	local response, err = SearchIndexAPI._requestMultipart(SearchIndexAPI.url("THUMBNAIL"), mimeChunks, 60)
	if not response then
		return false, err or "Unknown error"
	end
	if response.status == "success" then
		return true, nil
	end
	return false, response.error or "Unexpected response"
end
