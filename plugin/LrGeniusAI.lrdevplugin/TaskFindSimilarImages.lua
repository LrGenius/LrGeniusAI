--[[
    Find Similar Photos: Select one photo, find others similar by perceptual hash (and CLIP), or by a
    face on it (FindSimilarFaces.lua).
    1. User selects a single photo
    2. Optional dialog: search scope (current view / all indexed), max results, similarity strictness
    3. Call server find_similar API
    4. Create collection and show in Library
]]

local function showFindSimilarDialog(ctx)
	local f = LrView.osFactory()
	local bind = LrView.bind

	local props = LrBinding.makePropertyTable(ctx)
	props.searchScope = prefs.findSimilarScope or "all"
	props.maxResults = prefs.findSimilarMaxResults or 100
	props.phashStrictness = prefs.findSimilarPhashStrictness or "normal"
	props.similarityMode = prefs.findSimilarMode or "clip"

	-- A search by face covers everything indexed and has no strictness.
	local function comparesPhotos()
		return bind({
			key = "similarityMode",
			transform = function(mode)
				return mode ~= "face"
			end,
		})
	end

	local contents = f:column({
		bind_to_object = props,
		spacing = f:control_spacing(),
		f:static_text({
			title = LOC("$$$/LrGeniusAI/FindSimilarImages/SelectOptions=Search options:"),
			font = "<system/bold>",
		}),
		f:row({
			f:static_text({ title = LOC("$$$/LrGeniusAI/FindSimilarImages/FindBy=Find by:"), width = 120 }),
			f:popup_menu({
				value = bind("similarityMode"),
				items = {
					{
						title = LOC("$$$/LrGeniusAI/FindSimilarImages/ModePhash=Near duplicates (visual match)"),
						value = "phash",
					},
					{ title = LOC("$$$/LrGeniusAI/FindSimilarImages/ModeClip=Similar content (AI)"), value = "clip" },
					{ title = "Same person (faces)", value = "face" },
				},
				width = 260,
			}),
		}),
		f:row({
			f:static_text({ title = LOC("$$$/LrGeniusAI/FindSimilarImages/SearchIn=Search in:"), width = 120 }),
			f:popup_menu({
				value = bind("searchScope"),
				enabled = comparesPhotos(),
				items = {
					{ title = LOC("$$$/LrGeniusAI/FindSimilarImages/ScopeAll=All indexed photos"), value = "all" },
					{ title = LOC("$$$/LrGeniusAI/FindSimilarImages/ScopeView=Current view"), value = "view" },
				},
				width = 260,
			}),
		}),
		f:row({
			f:static_text({ title = LOC("$$$/LrGeniusAI/FindSimilarImages/MaxResults=Max results:"), width = 120 }),
			f:popup_menu({
				value = bind("maxResults"),
				enabled = comparesPhotos(),
				items = {
					{ title = "50", value = 50 },
					{ title = "100", value = 100 },
					{ title = "200", value = 200 },
					{ title = "500", value = 500 },
				},
				width = 120,
			}),
		}),
		f:row({
			f:static_text({ title = LOC("$$$/LrGeniusAI/FindSimilarImages/Similarity=Similarity:"), width = 120 }),
			f:popup_menu({
				value = bind("phashStrictness"),
				enabled = comparesPhotos(),
				items = {
					{
						title = LOC("$$$/LrGeniusAI/FindSimilarImages/Strict=Strict (near duplicates)"),
						value = "strict",
					},
					{ title = LOC("$$$/LrGeniusAI/FindSimilarImages/Normal=Normal"), value = "normal" },
					{ title = LOC("$$$/LrGeniusAI/FindSimilarImages/Loose=Loose (more variety)"), value = "loose" },
				},
				width = 260,
			}),
		}),
	})

	local result = LrDialogs.presentModalDialog({
		title = LOC("$$$/LrGeniusAI/FindSimilarImages/WindowTitle=Find Similar Photos"),
		contents = contents,
		actionVerb = LOC("$$$/LrGeniusAI/FindSimilarImages/Search=Find Similar"),
		cancelVerb = LOC("$$$/LrGeniusAI/common/Cancel=Cancel"),
	})
	if result ~= "ok" then
		return nil
	end

	prefs.findSimilarScope = props.searchScope
	prefs.findSimilarMaxResults = props.maxResults
	prefs.findSimilarPhashStrictness = props.phashStrictness
	prefs.findSimilarMode = props.similarityMode

	return {
		searchScope = props.searchScope,
		maxResults = props.maxResults,
		phashStrictness = props.phashStrictness,
		similarityMode = props.similarityMode,
	}
end

local function phashMaxHammingFromStrictness(strictness)
	if strictness == "strict" then
		return 5
	end
	if strictness == "loose" then
		return 18
	end
	return 10
end

-- Builds the collection and says how complete it is. `skipped` carries the
-- reasons the collection is smaller than the search result, so the "N photo(s)
-- added" line is not the only number the user has to reconcile (#375).
local function createCollectionFromPhotoIds(photoIds, collectionName, skipped)
	local catalog = LrApplication.activeCatalog()
	local photos = SearchIndexAPI.findPhotosByPhotoIds(photoIds)
	if #photos == 0 then
		LrDialogs.message(
			LOC("$$$/LrGeniusAI/FindSimilarImages/NoPhotosInCatalog=Not in catalog"),
			LOC(
				"$$$/LrGeniusAI/FindSimilarImages/NoPhotosInCatalogMessage=Similar photos were found in the index but are not in the current catalog."
			),
			"info"
		)
		return
	end

	-- photoIds are the IDs the search returned; findPhotosByPhotoIds logs and
	-- drops the ones the catalog has no photo for. Counted here so the shortfall
	-- is reported rather than showing up as an unexplained smaller number.
	local notes = skipped or {}
	local missingFromCatalog = #photoIds - #photos
	if missingFromCatalog > 0 then
		local note = tostring(missingFromCatalog)
			.. " of the "
			.. tostring(#photoIds)
			.. " matched photo(s) are not in the current catalog, so the collection is smaller than the number of matches"
		-- See TaskSemanticSearch: deleted photos the index cleanup has not
		-- caught up with yet.
		if IndexCleanup.requestSoon() then
			note = note .. ". Photos deleted from Lightroom are taken out of the search index now, in the background"
		end
		table.insert(notes, note)
	end

	local collectionSet, collection
	catalog:withWriteAccessDo("Create Collection Set", function()
		collectionSet = catalog:createCollectionSet(
			LOC("$$$/LrGeniusAI/FindSimilarImages/CollectionSetName=Similar Images"),
			nil,
			true
		)
	end, Defaults.catalogWriteAccessOptions)
	if not collectionSet then
		ErrorHandler.handleError(
			LOC("$$$/LrGeniusAI/FindSimilarImages/CollectionSetError=Collection set error"),
			LOC(
				"$$$/LrGeniusAI/FindSimilarImages/CollectionSetErrorMessage=Could not create collection set for similar images."
			)
		)
		return
	end

	catalog:withWriteAccessDo("Create Collection", function()
		collection = catalog:createCollection(collectionName, collectionSet, false)
	end, Defaults.catalogWriteAccessOptions)
	if not collection then
		ErrorHandler.handleError(
			LOC("$$$/LrGeniusAI/FindSimilarImages/CollectionError=Collection error"),
			LOC("$$$/LrGeniusAI/FindSimilarImages/CollectionErrorMessage=Could not create collection.")
		)
		return
	end

	local addWrite = catalog:withWriteAccessDo("Add Photos to Collection", function()
		collection:addPhotos(photos)
	end, Defaults.catalogWriteAccessOptions)
	-- "aborted" (the catalog stayed busy past the timeout) is returned, not
	-- thrown: the collection exists but is empty, and the run used to say the
	-- photos were added.
	if addWrite == "aborted" then
		ErrorHandler.handleError(
			"Could not add the photos to the collection",
			'The catalog was busy and the write timed out, so "' .. collectionName .. '" is empty. Run it again.'
		)
		return
	end

	catalog:setActiveSources({ collection })
	LrApplicationView.gridView()
	local doneMessage = LOC(
		'$$$/LrGeniusAI/People/CollectionCreated=^1 photo(s) added to collection "^2".',
		tostring(#photos),
		collectionName
	)
	if #notes > 0 then
		doneMessage = doneMessage .. "\n\nNot in the collection: " .. table.concat(notes, "; ") .. "."
	end
	LrDialogs.message(LOC("$$$/LrGeniusAI/FindSimilarImages/Done=Done"), doneMessage, "info")
end

LrTasks.startAsyncTask(function()
	LrFunctionContext.callWithContext("TaskFindSimilarImages", function(context)
		LrDialogs.attachErrorDialogToFunctionContext(context)
		if not Util.waitForServerDialog() then
			return
		end

		local catalog = LrApplication.activeCatalog()
		local targetPhotos = catalog:getTargetPhotos()
		if not targetPhotos or #targetPhotos == 0 then
			LrDialogs.message(
				LOC("$$$/LrGeniusAI/FindSimilarImages/NoPhotoTitle=No photo selected"),
				LOC("$$$/LrGeniusAI/FindSimilarImages/NoPhotoMessage=Please select a single photo in the Library."),
				"info"
			)
			return
		end
		if #targetPhotos > 1 then
			LrDialogs.message(
				LOC("$$$/LrGeniusAI/FindSimilarImages/SinglePhotoTitle=Select one photo"),
				LOC(
					"$$$/LrGeniusAI/FindSimilarImages/SinglePhotoMessage=Please select exactly one photo to find similar ones."
				),
				"info"
			)
			return
		end

		local options = showFindSimilarDialog(context)
		if not options then
			return
		end

		local photo = targetPhotos[1]
		if options.similarityMode == "face" then
			FindSimilarFaces.run(context, photo)
			return
		end

		local photoId, photoIdErr = SearchIndexAPI.getPhotoIdForPhoto(photo)
		if not photoId or photoId == "" then
			ErrorHandler.handleError(
				LOC("$$$/LrGeniusAI/FindSimilarImages/PhotoIdError=Could not get photo ID"),
				photoIdErr or "Photo has no ID yet. Run Tag & Describe first."
			)
			return
		end

		local scopePhotoIds = nil
		local scopePhotosWithoutId = 0
		if options.searchScope == "view" then
			local scopePhotos = PhotoSelector.getPhotosInScope("view")
			if not scopePhotos or #scopePhotos == 0 then
				LrDialogs.message(
					LOC("$$$/LrGeniusAI/common/InvalidViewTitle=Invalid View"),
					LOC(
						"$$$/LrGeniusAI/common/InvalidViewMessage=The 'Current view' scope only works when a folder or collection is selected."
					),
					"info"
				)
				return
			end
			scopePhotoIds = {}
			for _, p in ipairs(scopePhotos) do
				local id = SearchIndexAPI.getPhotoIdForPhoto(p)
				if id and id ~= "" and id ~= photoId then
					scopePhotoIds[#scopePhotoIds + 1] = id
				elseif not (id and id ~= "") then
					-- No usable ID means the search cannot be limited to this
					-- photo; it is left out of the scope rather than silently
					-- shrinking it (#375).
					scopePhotosWithoutId = scopePhotosWithoutId + 1
				end
			end
		end

		if scopePhotoIds and #scopePhotoIds == 0 then
			-- Sent without a scope, the search would cover the whole catalog.
			LrDialogs.message(
				"No similar images",
				scopePhotosWithoutId > 0
						and "None of the other photos in this view could be identified, so there was nothing to compare with."
					or "There are no other photos in this view to compare with.",
				"info"
			)
			return
		end

		local progressScope = LrProgressScope({
			title = LOC("$$$/LrGeniusAI/FindSimilarImages/ProgressTitle=Finding similar images..."),
			functionContext = context,
		})
		progressScope:setPortionComplete(0, 1)

		local apiOptions = {
			max_results = options.maxResults,
			phash_max_hamming = phashMaxHammingFromStrictness(options.phashStrictness),
			use_clip = true,
			similarity_mode = options.similarityMode or "phash",
		}
		if scopePhotoIds then
			apiOptions.scope_photo_ids = scopePhotoIds
		end

		local result, err = SearchIndexAPI.findSimilarImages(photoId, apiOptions)
		progressScope:setPortionComplete(1, 1)
		progressScope:done()

		if err then
			ErrorHandler.handleError(LOC("$$$/LrGeniusAI/FindSimilarImages/SearchError=Find similar failed"), err)
			return
		end

		-- Without results a warning is the reason (e.g. the photo is not indexed);
		-- next to results it says what they leave out.
		if result and result.warning then
			LrDialogs.message("Find Similar Photos", result.warning, "warning")
			if type(result.results) ~= "table" or #result.results == 0 then
				return
			end
		end

		local results = (result and result.results) and result.results or {}
		if #results == 0 then
			log:warn(
				"Find similar images: 0 results for photo_id=%s scope=%s phash_max_hamming=%s",
				photoId,
				options.searchScope,
				phashMaxHammingFromStrictness(options.phashStrictness)
			)
			LrDialogs.message(
				LOC("$$$/LrGeniusAI/FindSimilarImages/NoResultsTitle=No similar images"),
				LOC(
					"$$$/LrGeniusAI/FindSimilarImages/NoResultsMessage=No similar images found. The photo may not be indexed yet, or no other photos are similar enough. Run 'Tag & Describe' to ensure perceptual hashes are computed."
				),
				"info"
			)
			return
		end

		local photoIds = {}
		local seenIds = {}
		local rowsWithoutId = 0
		for _, r in ipairs(results) do
			local pid = r.photo_id or r.photo_uuid
			if pid and pid ~= photoId then
				-- The backend may return the same photo twice; adding it twice
				-- would inflate the "added" count below and hide the drops.
				if not seenIds[pid] then
					seenIds[pid] = true
					photoIds[#photoIds + 1] = pid
				end
			elseif not pid then
				-- A row with no ID cannot be resolved to a photo at all, so it
				-- is reported rather than only logged (#375).
				rowsWithoutId = rowsWithoutId + 1
			end
		end

		local skipped = {}
		if scopePhotosWithoutId > 0 then
			table.insert(
				skipped,
				tostring(scopePhotosWithoutId)
					.. " photo(s) in the current view have no usable ID and were not searched"
			)
		end
		if rowsWithoutId > 0 then
			table.insert(skipped, tostring(rowsWithoutId) .. " result row(s) carried no photo ID")
		end

		local collectionName = LOC(
			"$$$/LrGeniusAI/FindSimilarImages/CollectionName=Similar images @ ^1",
			LrDate.timeToW3CDate(LrDate.currentTime())
		)
		createCollectionFromPhotoIds(photoIds, collectionName, skipped)
	end)
end)
