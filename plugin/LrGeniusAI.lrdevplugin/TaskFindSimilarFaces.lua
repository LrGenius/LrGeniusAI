--[[
    Find Similar Faces: Select a face on the current photo, get its cluster, create a collection.
    1. Dialog shows detected faces on the photo
    2. User selects one face
    3. Fetch face cluster (person) from server
    4. Create collection and show in Library (same as People "Show in Library")
]]

--- Save face thumbnail (base64) to temp file. Sets face.thumbnail_path.
local function saveFaceThumbnail(face, index)
	local thumb = face and face.thumbnail
	if not thumb or thumb == "" then
		face.thumbnail_path = nil
		return
	end
	local tempDir = LrPathUtils.getStandardFilePath("temp")
	local tempFile = LrPathUtils.child(tempDir, "lrgenius_face_" .. tostring(index) .. ".jpg")
	local f = io.open(tempFile, "wb")
	if f then
		f:write(LrStringUtils.decodeBase64(thumb))
		f:close()
		face.thumbnail_path = tempFile
	else
		face.thumbnail_path = nil
	end
end

local function saveFaceThumbnails(faces)
	if not faces then
		return
	end
	for i, face in ipairs(faces) do
		saveFaceThumbnail(face, i)
	end
end

--- Resolve person name from person_id using persons list. Returns display name or nil.
local function getPersonNameForId(personId, persons)
	if not personId or personId == "" or not persons then
		return nil
	end
	for _, p in ipairs(persons) do
		if p.person_id == personId then
			local name = (p.name and p.name ~= "") and p.name or nil
			return name
		end
	end
	return nil
end

--- Show dialog with detected faces. Returns selected face index (1-based) or nil if canceled.
local function showFaceSelectionDialog(context, faces)
	local f = LrView.osFactory()
	local bind = LrView.bind

	local props = LrBinding.makePropertyTable(context)
	props.faces = faces
	props.selectedFaceIndex = (#faces > 0) and 1 or 0

	local listRows = {}
	for i, face in ipairs(faces) do
		local label
		if face.person_name and face.person_name ~= "" then
			label = LOC("$$$/LrGeniusAI/FindSimilarFaces/FaceWithName=Face ^1 (^2)", tostring(i), face.person_name)
		else
			label = LOC("$$$/LrGeniusAI/FindSimilarFaces/FaceNumber=Face ^1", tostring(i))
		end
		local thumbView = (face.thumbnail_path and face.thumbnail_path ~= "")
				and f:picture({ value = face.thumbnail_path, width = 48, height = 48 })
			or f:spacer({ width = 48, height = 48 })
		listRows[#listRows + 1] = f:row({
			spacing = f:control_spacing(),
			f:radio_button({ value = bind("selectedFaceIndex"), checked_value = i, title = "" }),
			thumbView,
			f:static_text({ title = label }),
		})
	end

	local listScroller = f:scrolled_view({
		horizontal_scroller = false,
		vertical_scroller = true,
		width = 320,
		height = 200,
		f:column({ unpack(listRows) }),
	})

	local contents = f:column({
		bind_to_object = props,
		spacing = f:control_spacing(),
		fill_horizontal = 1,
		f:static_text({
			title = LOC("$$$/LrGeniusAI/FindSimilarFaces/SelectFace=Select the face to search for:"),
			font = "<system/bold>",
		}),
		listScroller,
	})

	local result = LrDialogs.presentModalDialog({
		title = LOC("$$$/LrGeniusAI/FindSimilarFaces/WindowTitle=Find Similar Faces"),
		contents = contents,
		actionVerb = LOC("$$$/LrGeniusAI/FindSimilarFaces/Search=Search"),
		cancelVerb = LOC("$$$/LrGeniusAI/common/Cancel=Cancel"),
	})
	if result == "cancel" then
		return nil
	end
	return props.selectedFaceIndex
end

-- Create collection from photo IDs and show in Library (same pattern as TaskPeople doShowInLibrary).
local function createCollectionFromPhotoIds(photoIds, collectionName)
	local catalog = LrApplication.activeCatalog()
	local photos = SearchIndexAPI.findPhotosByPhotoIds(photoIds)
	if #photos == 0 then
		LrDialogs.message(
			LOC("$$$/LrGeniusAI/FindSimilarFaces/NoPhotosInCatalog=Not in catalog"),
			LOC(
				"$$$/LrGeniusAI/FindSimilarFaces/PersonPhotosNotInCatalog=Photos for this person are not in the current catalog."
			),
			"info"
		)
		return
	end

	local collectionSet, collection
	local okSet, setErr = LrTasks.pcall(function()
		catalog:withWriteAccessDo("Create Collection Set", function()
			collectionSet =
				catalog:createCollectionSet(LOC("$$$/LrGeniusAI/People/CollectionSetName=People"), nil, true)
		end, Defaults.catalogWriteAccessOptions)
	end)
	if not okSet then
		ErrorHandler.handleError(LOC("$$$/LrGeniusAI/People/CollectionSetError=Collection set error"), tostring(setErr))
		return
	end
	if not collectionSet then
		ErrorHandler.handleError(
			LOC("$$$/LrGeniusAI/People/CollectionSetError=Collection set error"),
			LOC("$$$/LrGeniusAI/People/CollectionSetErrorMessage=Could not create collection set for people.")
		)
		return
	end

	local okCollection, collectionErr = LrTasks.pcall(function()
		catalog:withWriteAccessDo("Create Collection", function()
			collection = catalog:createCollection(collectionName, collectionSet, false)
		end, Defaults.catalogWriteAccessOptions)
	end)
	if not okCollection then
		ErrorHandler.handleError(LOC("$$$/LrGeniusAI/People/CollectionError=Collection error"), tostring(collectionErr))
		return
	end
	if not collection then
		ErrorHandler.handleError(
			LOC("$$$/LrGeniusAI/People/CollectionError=Collection error"),
			LOC("$$$/LrGeniusAI/People/CollectionErrorMessage=Could not create collection for this person.")
		)
		return
	end

	local okAddPhotos, addPhotosErr = LrTasks.pcall(function()
		return catalog:withWriteAccessDo("Add Photos to Collection", function()
			collection:addPhotos(photos)
		end, Defaults.catalogWriteAccessOptions)
	end)
	-- "aborted" (the catalog stayed busy past the timeout) is returned, not
	-- thrown: the collection exists but is empty, and the run used to say the
	-- photos were added.
	if okAddPhotos and addPhotosErr == "aborted" then
		okAddPhotos = false
		addPhotosErr = 'The catalog was busy and the write timed out, so "'
			.. collectionName
			.. '" is empty. Run it again.'
	end
	if not okAddPhotos then
		ErrorHandler.handleError(LOC("$$$/LrGeniusAI/People/CollectionError=Collection error"), tostring(addPhotosErr))
		return
	end

	catalog:setActiveSources({ collection })
	LrApplicationView.gridView()
	LrDialogs.message(
		LOC("$$$/LrGeniusAI/People/Done=Done"),
		LOC(
			'$$$/LrGeniusAI/People/CollectionCreated=^1 photo(s) added to collection "^2".',
			tostring(#photos),
			collectionName
		),
		"info"
	)
end

LrTasks.startAsyncTask(function()
	LrFunctionContext.callWithContext("TaskFindSimilarFaces", function(context)
		LrDialogs.attachErrorDialogToFunctionContext(context)
		if not Util.waitForServerDialog() then
			return
		end

		local catalog = LrApplication.activeCatalog()
		local targetPhotos = catalog:getTargetPhotos()
		if not targetPhotos or #targetPhotos == 0 then
			LrDialogs.message(
				LOC("$$$/LrGeniusAI/FindSimilarFaces/NoPhotoTitle=No photo selected"),
				LOC("$$$/LrGeniusAI/FindSimilarFaces/NoPhotoMessage=Please select a single photo in the Library."),
				"info"
			)
			return
		end
		if #targetPhotos > 1 then
			LrDialogs.message(
				LOC("$$$/LrGeniusAI/FindSimilarFaces/SinglePhotoTitle=Select one photo"),
				LOC(
					"$$$/LrGeniusAI/FindSimilarFaces/SinglePhotoMessage=Please select exactly one photo to find similar faces."
				),
				"info"
			)
			return
		end

		-- One request per detected face, so the run can show where it is. Cancel
		-- is deliberately not offered (#402): each request is atomic, so a cancel
		-- could only be honoured between them, which is not what the control
		-- would promise.
		local progressScope = LrProgressScope({
			title = "Finding similar faces...",
			functionContext = context,
		})
		progressScope:setCancelable(false)

		progressScope:setCaption("Preparing the photo...")

		local photo = targetPhotos[1]
		local path = SearchIndexAPI.exportPhotoForIndexing(photo)
		if not path or not LrFileUtils.exists(path) then
			ErrorHandler.handleError(
				LOC("$$$/LrGeniusAI/FindSimilarFaces/ExportError=Export failed"),
				"Could not export photo for face detection."
			)
			return
		end

		local imageBase64 = Util.encodePhotoToBase64(path)
		LrFileUtils.delete(path)
		if not imageBase64 then
			ErrorHandler.handleError(
				LOC("$$$/LrGeniusAI/FindSimilarFaces/ExportError=Export failed"),
				"Could not read exported image."
			)
			return
		end

		-- 1) Detect faces
		progressScope:setCaption("Detecting faces...")
		local detectResp, err = SearchIndexAPI.detectFacesInImage(imageBase64)
		if err then
			ErrorHandler.handleError(LOC("$$$/LrGeniusAI/FindSimilarFaces/DetectError=Face detection failed"), err)
			return
		end

		if detectResp and detectResp.warning then
			LrDialogs.message(
				LOC("$$$/LrGeniusAI/common/BackendWarning=Backend Warning"),
				detectResp.warning,
				"warning"
			)
		end

		local faces = (detectResp and detectResp.faces) and detectResp.faces or {}
		if #faces == 0 then
			LrDialogs.message(
				LOC("$$$/LrGeniusAI/FindSimilarFaces/NoFacesTitle=No faces found"),
				LOC("$$$/LrGeniusAI/FindSimilarFaces/NoFacesMessage=No faces were detected on this photo."),
				"info"
			)
			return
		end

		saveFaceThumbnails(faces)

		-- Resolve person names for each face (quick query per face, then look up name)
		local resolutionWarnings = {}
		local personsResp, personsErr = SearchIndexAPI.getPersons()
		if personsErr then
			log:warn("getPersons failed during face resolution: " .. tostring(personsErr))
			table.insert(
				resolutionWarnings,
				"The list of people could not be read, so matched faces are named generically."
			)
		end
		if personsResp and personsResp.warning then
			log:warn("getPersons warning during face resolution: " .. tostring(personsResp.warning))
			table.insert(resolutionWarnings, tostring(personsResp.warning))
		end
		local persons = (personsResp and personsResp.persons) and personsResp.persons or {}
		progressScope:setPortionComplete(0, #faces)
		for i, face in ipairs(faces) do
			progressScope:setCaption("Looking up face " .. tostring(i) .. " of " .. tostring(#faces))
			local qResp, qErr = SearchIndexAPI.queryFacesByImage(imageBase64, i - 1, 1)
			if qErr then
				log:warn(
					"queryFacesByImage failed during face resolution (idx "
						.. tostring(i - 1)
						.. "): "
						.. tostring(qErr)
				)
				table.insert(resolutionWarnings, "One of the faces could not be looked up, so it is not named.")
			end
			for _, warning in ipairs(Util.responseWarnings(qResp)) do
				log:warn(
					"queryFacesByImage warning during face resolution (idx " .. tostring(i - 1) .. "): " .. warning
				)
				table.insert(resolutionWarnings, warning)
			end
			local qResults = (qResp and qResp.results) and qResp.results or {}
			if qResults[1] and qResults[1].person_id then
				local name = getPersonNameForId(qResults[1].person_id, persons)
				if name then
					face.person_name = name
				end
			end
			progressScope:setPortionComplete(i, #faces)
		end

		-- 2) User selects face (1-based index)
		local selectedIndex = showFaceSelectionDialog(context, faces)
		if not selectedIndex or selectedIndex < 1 or selectedIndex > #faces then
			return
		end

		-- 3) Query similar faces (face_index is 0-based)
		progressScope:setCaption("Finding similar faces...")
		local faceIndex = selectedIndex - 1
		local queryResp
		queryResp, err = SearchIndexAPI.queryFacesByImage(imageBase64, faceIndex, 500)
		if err then
			ErrorHandler.handleError(LOC("$$$/LrGeniusAI/FindSimilarFaces/QueryError=Search failed"), err)
			return
		end
		-- Faces left out of the search (found with the other face recognizer)
		-- explain an empty or short result, so they are shown either way.
		local queryWarnings = Util.formatWarningList(Util.responseWarnings(queryResp))

		local results = (queryResp and queryResp.results) and queryResp.results or {}
		if #results == 0 then
			LrDialogs.message(
				LOC("$$$/LrGeniusAI/FindSimilarFaces/NoResultsTitle=No similar faces"),
				queryWarnings
					or LOC(
						"$$$/LrGeniusAI/FindSimilarFaces/NoResultsMessage=No similar faces found in the index. Run 'Analyze & Index' with face detection enabled."
					),
				queryWarnings and "warning" or "info"
			)
			return
		end
		if queryWarnings then
			LrDialogs.message(LOC("$$$/LrGeniusAI/common/BackendWarning=Backend Warning"), queryWarnings, "warning")
		end

		-- 4) Get cluster: prefer person_id from first result, then get all photos for that person
		progressScope:setCaption("Collecting the matching photos...")
		local personId = results[1].person_id
		local photoIds = {}
		if personId and personId ~= "" then
			local personResp, personErr = SearchIndexAPI.getPhotosForPerson(personId)

			if personErr then
				log:warn("getPhotosForPerson failed: " .. tostring(personErr))
				table.insert(
					resolutionWarnings,
					"The photos for the matched person could not be listed, so the collection may be missing some photos."
				)
			elseif personResp and personResp.warning then
				log:warn("getPhotosForPerson warning: " .. tostring(personResp.warning))
				table.insert(resolutionWarnings, tostring(personResp.warning))
			end

			if not personErr and personResp and (personResp.photo_ids or personResp.photo_uuids) then
				photoIds = personResp.photo_ids or personResp.photo_uuids
			end
		end
		if #photoIds == 0 then
			local seen = {}
			for _, r in ipairs(results) do
				local photoId = r.photo_id or r.photo_uuid
				if photoId and not seen[photoId] then
					seen[photoId] = true
					table.insert(photoIds, photoId)
				end
			end
		end

		if #photoIds == 0 then
			LrDialogs.message(
				LOC("$$$/LrGeniusAI/FindSimilarFaces/NoResultsTitle=No similar faces"),
				LOC("$$$/LrGeniusAI/FindSimilarFaces/NoPhotosForFace=No photos found for this face."),
				"info"
			)
			return
		end

		-- Collection name: use person name when available (same as People "Show in Library")
		local personDisplayName
		if personId and personId ~= "" then
			local personsResp2, personsErr2 = SearchIndexAPI.getPersons()
			if personsErr2 then
				log:warn("getPersons failed during collection naming: " .. tostring(personsErr2))
				table.insert(
					resolutionWarnings,
					"The list of people could not be read, so the new collection is named generically."
				)
			end
			local personsList = (personsResp2 and personsResp2.persons) and personsResp2.persons or {}
			personDisplayName = getPersonNameForId(personId, personsList)
		end
		if not personDisplayName or personDisplayName == "" then
			personDisplayName = LOC("$$$/LrGeniusAI/FindSimilarFaces/SimilarFaces=Similar Faces")
		end
		local collectionName = string.format("%s @ %s", personDisplayName, LrDate.timeToW3CDate(LrDate.currentTime()))
		progressScope:done()
		if #resolutionWarnings > 0 then
			LrDialogs.message(
				"Search completed with warnings",
				"Some lookups failed, so the collection may be missing photos or use a generic name where a person name could not be resolved:\n\n"
					.. tostring(SearchIndexAPI.condenseMessages(resolutionWarnings)),
				"warning"
			)
		end
		createCollectionFromPhotoIds(photoIds, collectionName)
	end)
end)
