local function showCullDialog(ctx)
	local f = LrView.osFactory()
	local bind = LrView.bind
	local share = LrView.share

	local props = LrBinding.makePropertyTable(ctx)
	props.scope = prefs.cullScope or "selected"
	props.timeDeltaSeconds = prefs.cullTimeDeltaSeconds or 2
	props.cullingPreset = prefs.cullPreset or "auto"
	props.createDuplicatesCollection = prefs.cullCreateDuplicatesCollection ~= false
	props.keyPeople = prefs.cullKeyPeople == true
	props.useTaste = prefs.cullUseTaste == true
	props.cullStrength = prefs.cullStrength or "balanced"
	props.keepMode = prefs.cullKeepMode or "burst"
	props.keepAmount = prefs.cullKeepAmount or 20
	props.highlightsCount = prefs.cullHighlightsCount or 0
	-- Flags are what a photographer culls *with*, so picks are flagged by
	-- default; rejects are opt-in because a reject flag is one menu command
	-- away from deleting files. Both honour existing flags unless told not to.
	props.flagPicks = prefs.cullFlagPicks ~= false
	props.flagRejects = prefs.cullFlagRejects == true
	props.overwriteUserMarks = prefs.cullOverwriteUserMarks == true
	props.rateByDecision = prefs.cullRateByDecision == true
	props.labelStrongMoment = prefs.cullLabelStrongMoment ~= false

	local contents = f:column({
		bind_to_object = props,
		spacing = f:control_spacing(),
		f:group_box({
			title = LOC("$$$/LrGeniusAI/CullTask/ScopeGroup=Scope"),
			fill_horizontal = 1,
			f:row({
				f:static_text({
					title = LOC("$$$/LrGeniusAI/CullTask/ScopeLabel=Apply to:"),
					width = share("labelWidth"),
				}),
				f:popup_menu({
					value = bind("scope"),
					items = {
						{ title = LOC("$$$/LrGeniusAI/common/ScopeSelected=Selected photos only"), value = "selected" },
						{ title = LOC("$$$/LrGeniusAI/common/ScopeView=Current view"), value = "view" },
					},
					width = 260,
				}),
			}),
		}),
		f:group_box({
			title = LOC("$$$/LrGeniusAI/CullTask/OptionsGroup=Options"),
			fill_horizontal = 1,
			f:row({
				f:static_text({
					title = LOC("$$$/LrGeniusAI/CullTask/TimeDeltaLabel=Burst time window (seconds):"),
					width = share("labelWidth"),
				}),
				f:combo_box({
					value = bind("timeDeltaSeconds"),
					items = {
						{ title = "Auto (from preset)", value = "auto" },
						{ title = "1", value = 1 },
						{ title = "2", value = 2 },
						{ title = "3", value = 3 },
						{ title = "5", value = 5 },
					},
					width = 160,
					tooltip = "Auto uses the preset's own window: 1 s for Default, Portrait and Street, "
						.. "2 s for Event, 3 s for Sports.",
				}),
			}),
			f:row({
				f:static_text({
					title = "Cull strength:",
					width = share("labelWidth"),
				}),
				f:popup_menu({
					value = bind("cullStrength"),
					items = {
						{ title = "Gentle (keep more alternates)", value = "gentle" },
						{ title = "Balanced", value = "balanced" },
						{ title = "Strict (one keeper per burst where possible)", value = "strict" },
					},
					width = 260,
					tooltip = "How far below the pick a frame must score to become a reject candidate. "
						.. "Blur, blinks and blocked faces are rejected at the same thresholds whatever you choose.",
				}),
			}),
			f:row({
				f:static_text({
					title = "Keep:",
					width = share("labelWidth"),
				}),
				f:popup_menu({
					value = bind("keepMode"),
					items = {
						{ title = "The pick of every burst", value = "burst" },
						{ title = "A number of photos", value = "count" },
						{ title = "A share of the photos (%)", value = "percent" },
					},
					width = 200,
					tooltip = "A number or a share chooses across the whole selection: the best of every "
						.. "scene first, then the best of the rest that are unlike what is chosen.",
				}),
				f:edit_field({
					value = bind("keepAmount"),
					width_in_digits = 5,
					min = 1,
					max = 100000,
					precision = 0,
					enabled = LrView.bind({
						key = "keepMode",
						transform = function(mode)
							return mode ~= "burst"
						end,
					}),
				}),
			}),
			f:row({
				f:static_text({
					title = "Highlights:",
					width = share("labelWidth"),
				}),
				f:edit_field({
					value = bind("highlightsCount"),
					width_in_digits = 4,
					min = 0,
					max = 1000,
					precision = 0,
					tooltip = "The best photos of the shoot, kept apart from each other, in a "
						.. "'Highlights' collection: for a sneak peek. 0 for none.",
				}),
				f:static_text({ title = "(0 for none)" }),
			}),
			f:row({
				f:static_text({
					title = LOC("$$$/LrGeniusAI/CullTask/PresetLabel=Culling preset:"),
					width = share("labelWidth"),
				}),
				f:popup_menu({
					value = bind("cullingPreset"),
					items = {
						{ title = "Auto (each burst by its genre)", value = "auto" },
						{ title = "Default (sharpness, exposure, faces)", value = "default" },
						{
							title = "Portrait (faces and expression)",
							value = "portrait",
						},
						{
							title = "Street (candid moments)",
							value = "street",
						},
						{
							title = "Event (people, emotion, moments)",
							value = "event",
						},
						{
							title = "Sports (action and emotion)",
							value = "sports",
						},
						{
							title = "Wildlife (animals, the subject sharp)",
							value = "wildlife",
						},
					},
					width = 260,
				}),
			}),
			f:checkbox({
				value = bind("keyPeople"),
				title = "Judge the key people first",
				tooltip = "The people you named in People, and those in many of these photos: a frame is "
					.. "judged by their eyes and focus, however small they are in it. Adds face "
					.. "recognition to the preparation, which takes longer.",
			}),
			f:checkbox({
				value = bind("useTaste"),
				title = "Use my culling style",
				tooltip = "Reorders each burst the way you cull, as learned by 'Learn My Culling Style' "
					.. "from photos you culled yourself. Reject candidates stay rejects.",
			}),
			f:checkbox({
				value = bind("createDuplicatesCollection"),
				title = LOC(
					"$$$/LrGeniusAI/CullTask/CreateDuplicates=Create 'Duplicates / Near Duplicates' collection"
				),
			}),
		}),
		f:group_box({
			title = "Lightroom flags and ratings",
			fill_horizontal = 1,
			f:checkbox({
				value = bind("flagPicks"),
				title = "Flag picks (P)",
				tooltip = "Sets the Pick flag on the best usable frame of every group.",
			}),
			f:checkbox({
				value = bind("flagRejects"),
				title = "Flag reject candidates as rejected (X)",
				tooltip = "Sets the Reject flag on reject candidates. Nothing is deleted: "
					.. "Photo > Delete Rejected Photos is still your decision.",
			}),
			f:checkbox({
				value = bind("rateByDecision"),
				title = "Star ratings: picks 3 stars, alternates 2 stars",
				tooltip = "Reject candidates get no stars; the reject flag is their mark.",
			}),
			f:checkbox({
				value = bind("labelStrongMoment"),
				title = "Purple label on rejects with the group's strongest moment ('look before deleting')",
			}),
			f:checkbox({
				value = bind("overwriteUserMarks"),
				title = "Also overwrite flags, stars and labels I set myself",
				tooltip = "Marks an earlier cull wrote are always updated to this run's decisions. "
					.. "Your own flags, stars and labels are left alone unless this is on. "
					.. "Everything is one undo step either way.",
			}),
			f:static_text({
				title = "Brackets, focus stacks and panoramas are never flagged or rated.",
				text_color = LrColor(0.5, 0.5, 0.5),
			}),
		}),
	})

	local result = LrDialogs.presentModalDialog({
		title = LOC("$$$/LrGeniusAI/CullTask/WindowTitle=Cull Similar Photos"),
		contents = contents,
		actionVerb = LOC("$$$/LrGeniusAI/CullTask/Run=Cull"),
		cancelVerb = LOC("$$$/LrGeniusAI/common/Cancel=Cancel"),
	})

	if result ~= "ok" then
		return nil
	end

	prefs.cullScope = props.scope
	prefs.cullTimeDeltaSeconds = props.timeDeltaSeconds
	prefs.cullPreset = props.cullingPreset
	prefs.cullCreateDuplicatesCollection = props.createDuplicatesCollection
	prefs.cullKeyPeople = props.keyPeople
	prefs.cullUseTaste = props.useTaste
	prefs.cullStrength = props.cullStrength
	prefs.cullKeepMode = props.keepMode
	prefs.cullKeepAmount = props.keepAmount
	prefs.cullHighlightsCount = props.highlightsCount
	prefs.cullFlagPicks = props.flagPicks
	prefs.cullFlagRejects = props.flagRejects
	prefs.cullOverwriteUserMarks = props.overwriteUserMarks
	prefs.cullRateByDecision = props.rateByDecision
	prefs.cullLabelStrongMoment = props.labelStrongMoment

	return {
		scope = props.scope,
		timeDeltaSeconds = props.timeDeltaSeconds,
		cullingPreset = props.cullingPreset,
		createDuplicatesCollection = props.createDuplicatesCollection,
		keyPeople = props.keyPeople,
		useTaste = props.useTaste,
		cullStrength = props.cullStrength,
		keepMode = props.keepMode,
		keepAmount = props.keepAmount,
		highlightsCount = props.highlightsCount,
		flagPicks = props.flagPicks,
		flagRejects = props.flagRejects,
		overwriteUserMarks = props.overwriteUserMarks,
		rateByDecision = props.rateByDecision,
		labelStrongMoment = props.labelStrongMoment,
	}
end

local function dedupePhotoIds(photoIds)
	local result = {}
	local seen = {}
	for _, photoId in ipairs(photoIds or {}) do
		if photoId and not seen[photoId] then
			table.insert(result, photoId)
			seen[photoId] = true
		end
	end
	return result
end

local function photosFromIds(photoIds, photoById, missing)
	local photos = {}
	for _, photoId in ipairs(dedupePhotoIds(photoIds)) do
		local photo = photoById[photoId]
		if photo then
			table.insert(photos, photo)
		else
			log:warn("Cull task: photo not found in catalog for photo_id " .. tostring(photoId))
			if missing then
				missing[photoId] = true
			end
		end
	end
	return photos
end

---
-- Runs the fast cull ingest for photos the backend is missing culling data
-- for. `tasks` comes from `Util.cullPrepTasks`: `{"cull"}` computes exactly
-- what technical culling reads — pHash, image metrics and face quality — and
-- skips the SigLIP2 embedding and the LLM. That is the difference between
-- seconds and tens of minutes on a freshly imported shoot. A preset that
-- judges the moment adds `embeddings`, because the moment is read from it;
-- still no LLM.
--
-- Originals are sent by path when the backend is on this machine; otherwise
-- each photo is exported to a temporary JPEG and uploaded, and the temp file
-- is removed afterwards.
-- @param tasks table Index tasks to send.
-- @return number|nil processed count, string|nil error, string|nil warnings
local function cullPrepare(missingIds, photoById, progressScope, tasks)
	local total = #missingIds
	local processed = 0
	local failures = 0
	-- "file: why" for each photo that could not be prepared. Partial failure
	-- used to reach the log only: culling ran, and the user was never told
	-- that some photos went in without what they were being prepared for.
	local failureReasons = {}
	local function noteFailure(photo, why)
		failures = failures + 1
		local name = photo and photo:getFormattedMetadata("fileName") or "a photo"
		table.insert(failureReasons, tostring(name) .. ": " .. tostring(why or "unknown error"))
	end
	local byReference = SearchIndexAPI.isLocalBackend()
	-- A photo that indexes successfully can still have lost a signal culling
	-- reads — a face model that is not downloaded yet is the common one, and
	-- it costs every photo its face-quality score. Dropping these on the floor
	-- meant the run looked clean and the picks were quietly worse.
	local warningsSeen = {}
	local warningsList = {}
	local warningsTotal = 0

	-- `warningsTotal` counts occurrences so the dialog can say "and N more",
	-- while `warningsList` holds each distinct message once.
	--
	-- The backend's request-level `warnings` is the union of the per-photo
	-- lists, so counting an occurrence from both would report roughly twice as
	-- many as happened. Per-photo entries are counted each time; a request-level
	-- one is only counted if nothing else has already reported it, which keeps
	-- a genuinely request-scoped warning from being dropped.
	local function noteWarnings(list, countEach)
		if type(list) ~= "table" then
			return
		end
		for _, w in ipairs(list) do
			local seen = warningsSeen[w]
			if not seen then
				warningsSeen[w] = true
				table.insert(warningsList, w)
			end
			if countEach or not seen then
				warningsTotal = warningsTotal + 1
			end
		end
	end

	-- Rebuilt per photo rather than hoisted: exposure_bias is the one per-photo
	-- field this fast path carries, and it is what lets the backend recognise
	-- an exposure bracket instead of nominating most of it for deletion.
	-- Sharing one table across the loop would give every photo the first one's
	-- compensation.
	local function indexOptionsFor(photo)
		local indexOptions = {
			tasks = tasks,
			regenerate_metadata = false,
			-- The exported JPEG is named after the photo but is not the photo.
			original_filename = photo:getFormattedMetadata("fileName"),
		}
		local exposureBias = photo:getRawMetadata("exposureBias")
		if type(exposureBias) == "number" then
			indexOptions.exposure_bias = exposureBias
		end
		-- The capture time is what burst grouping runs on. This path used to
		-- leave it out, so every photo it prepared was undated to the backend
		-- and the grouper matched it against the whole selection by hash and
		-- embedding alone: on a real ceremony that chained 123 frames into one
		-- group with a single pick. Same fields as Analyze & Index sends.
		local datetime = photo:getRawMetadata("dateTime")
		if type(datetime) == "number" then
			indexOptions.date_time = LrDate.timeToW3CDate(datetime)
			indexOptions.date_time_unix = LrDate.timeToPosixDate(datetime)
		end
		return indexOptions
	end

	-- One photo on its own. Also the fallback for anything a group did not
	-- come back with, so a grouped request that fails outright costs nothing
	-- beyond the retry.
	local function prepareOne(photoId, photo)
		-- `result` is the decoded response on success and an error string on
		-- failure; both matter here, so it is read either way.
		local ok, result
		if byReference then
			local path = photo:getRawMetadata("path")
			ok, result = SearchIndexAPI.analyzeAndIndexPhotoByReference(photoId, path, indexOptionsFor(photo))
		else
			local exported = SearchIndexAPI.exportPhotoForIndexing(photo)
			if exported then
				ok, result = SearchIndexAPI.analyzeAndIndexPhoto(photoId, exported, indexOptionsFor(photo))
				LrFileUtils.delete(exported)
			else
				ok, result = false, "could not export photo for upload"
			end
		end
		if ok then
			if type(result) == "table" then
				-- A single-photo request: its request-level list is that
				-- photo's own warnings.
				noteWarnings(result.warnings, true)
			end
			return true
		end
		log:warn("Cull prepare failed for " .. tostring(photoId) .. ": " .. tostring(result))
		return false, result
	end

	-- The prep tasks never reach an LLM, so the group is sized for the
	-- server's decode throughput rather than a context window. Grouping only
	-- pays off when the backend reads the originals itself; the upload path
	-- still sends one exported JPEG at a time.
	local groupSize = Util.groupedBatchSize(nil, byReference, byReference, prefs and prefs.indexBatchSize, false)

	local index = 1
	while index <= total do
		if progressScope and progressScope:isCanceled() then
			return processed, nil
		end

		-- Photos the catalog no longer has still advance the counter, so the
		-- progress bar stays tied to position in `missingIds`.
		local chunk = {}
		while #chunk < groupSize and index <= total do
			local photoId = missingIds[index]
			local photo = photoById[photoId]
			if photo then
				table.insert(chunk, { photoId = photoId, photo = photo })
			end
			index = index + 1
		end

		local outcomes = {}
		if byReference and #chunk > 1 then
			local entries = {}
			for _, item in ipairs(chunk) do
				local path = item.photo:getRawMetadata("path")
				if path then
					table.insert(entries, {
						photoId = item.photoId,
						filePath = path,
						options = indexOptionsFor(item.photo),
					})
				end
			end
			if #entries > 0 then
				if progressScope then
					progressScope:setCaption(
						LOC(
							"$$$/LrGeniusAI/CullTask/PrepProgress=Preparing ^1/^2...",
							tostring(index - 1),
							tostring(total)
						)
					)
				end
				local ok, response = SearchIndexAPI.analyzeAndIndexPhotosByReference(entries, {
					tasks = tasks,
					regenerate_metadata = false,
				})
				-- A transport-level failure has no per-photo detail, so every
				-- photo in the chunk falls through to its own request rather
				-- than being written off on the group's behalf.
				if type(response) == "table" then
					noteWarnings(response.warnings, false)
					outcomes = Util.resultsByPhotoId(response.results)
				else
					log:warn(
						"Grouped cull prepare failed (" .. tostring(response) .. "); falling back to single photos"
					)
				end
				if not ok then
					log:warn("Grouped cull prepare reported failures; affected photos fall back to single sends")
				end
			end
		end

		for _, item in ipairs(chunk) do
			local outcome = outcomes[item.photoId]
			if outcome == nil then
				local prepared, why = prepareOne(item.photoId, item.photo)
				if prepared then
					processed = processed + 1
				else
					noteFailure(item.photo, why)
				end
			elseif outcome.success then
				processed = processed + 1
				noteWarnings(outcome.warnings, true)
			else
				noteFailure(item.photo, outcome.error)
				log:warn("Cull prepare failed for " .. tostring(item.photoId) .. ": " .. tostring(outcome.error))
			end
		end

		if progressScope then
			progressScope:setPortionComplete(index - 1, total)
			progressScope:setCaption(
				LOC("$$$/LrGeniusAI/CullTask/PrepProgress=Preparing ^1/^2...", tostring(index - 1), tostring(total))
			)
		end
		LrTasks.yield()
	end

	-- Partial failure is not fatal: culling still runs on whatever succeeded,
	-- and the backend reports the rest via summary.unindexed_count.
	if processed == 0 and failures > 0 then
		return nil, LOC("$$$/LrGeniusAI/CullTask/PrepAllFailed=None of the photos could be prepared.")
	end
	-- One missing model warns once per photo, so the dialog shows a handful
	-- and counts the rest: a wall of identical lines is as unreadable as no
	-- message at all.
	local combinedWarnings
	if failures > 0 then
		local shown = {}
		for i = 1, math.min(3, #failureReasons) do
			table.insert(shown, failureReasons[i])
		end
		combinedWarnings = string.format(
			"%d of %d photos could not be prepared. Culling skips those with no culling data and ranks the rest "
				.. "without the signals they are missing:\n%s",
			failures,
			processed + failures,
			table.concat(shown, "\n")
		)
		if #failureReasons > #shown then
			combinedWarnings = combinedWarnings .. "\n" .. string.format("... and %d more", #failureReasons - #shown)
		end
	end
	if #warningsList > 0 then
		local shown = {}
		for i = 1, math.min(5, #warningsList) do
			table.insert(shown, warningsList[i])
		end
		local warningText = table.concat(shown, "\n")
		if warningsTotal > #shown then
			warningText = warningText
				.. "\n"
				.. LOC("$$$/LrGeniusAI/common/MoreWarnings=... and ^1 more warnings", tostring(warningsTotal - #shown))
		end
		combinedWarnings = combinedWarnings and (combinedWarnings .. "\n\n" .. warningText) or warningText
	end
	return processed, nil, combinedWarnings
end

local function formatMetric(value)
	if type(value) ~= "number" then
		return tostring(value or "")
	end
	return string.format("%.4f", value)
end

LrTasks.startAsyncTask(function()
	LrFunctionContext.callWithContext("TaskCullPhotos", function(context)
		LrDialogs.attachErrorDialogToFunctionContext(context)
		if not Util.waitForServerDialog() then
			return
		end

		local options = showCullDialog(context)
		if not options then
			return
		end

		local photosToProcess, status = PhotoSelector.getPhotosInScope(options.scope)
		if not photosToProcess or #photosToProcess == 0 then
			if status == "Invalid view" then
				LrDialogs.message(
					LOC("$$$/LrGeniusAI/common/InvalidViewTitle=Invalid View"),
					LOC(
						"$$$/LrGeniusAI/common/InvalidViewMessage=The 'Current view' scope only works when a folder or collection is selected."
					),
					"info"
				)
			else
				LrDialogs.message(
					LOC("$$$/LrGeniusAI/common/NoPhotosTitle=No Photos Found"),
					LOC("$$$/LrGeniusAI/common/NoPhotosMessage=No photos found in the selected scope."),
					"info"
				)
			end
			return
		end

		local photoIds = {}
		local photoById = {}
		local photosWithoutId = 0
		for _, photo in ipairs(photosToProcess) do
			local photoId, photoIdErr = SearchIndexAPI.getPhotoIdForPhoto(photo)
			if photoId then
				-- A virtual copy has its master's ID. The result goes to the
				-- master where both are here, not to whichever came last.
				if photoById[photoId] == nil then
					table.insert(photoIds, photoId)
					photoById[photoId] = photo
				elseif not photo:getRawMetadata("isVirtualCopy") then
					photoById[photoId] = photo
				end
			else
				photosWithoutId = photosWithoutId + 1
				log:error("Cull task: skipping photo due to missing photo_id: " .. tostring(photoIdErr))
			end
		end

		if #photoIds == 0 then
			LrDialogs.message(
				LOC("$$$/LrGeniusAI/CullTask/NoPhotoIdsTitle=No usable photos"),
				LOC(
					"$$$/LrGeniusAI/CullTask/NoPhotoIdsMessage=None of the selected photos could be prepared for culling."
				),
				"info"
			)
			return
		end

		-- Pre-flight: the backend drops photos it has no record for, so an
		-- unanalyzed folder used to come back as an empty result with no
		-- explanation. Ask first, and offer the fast cull-only ingest, which
		-- computes just what culling reads (pHash, image metrics, face quality)
		-- and skips the LLM entirely. Presets that judge the moment also need
		-- the embedding, so a photo culled before with the default preset
		-- counts as unprepared for them.
		local prepTasks = Util.cullPrepTasks(options.cullingPreset, options.keyPeople)
		local judgesMoment = Util.cullPresetJudgesMoment(options.cullingPreset)
		local missing, missingErr = SearchIndexAPI.checkUnprocessedPhotoIds(photoIds, prepTasks)
		if missingErr then
			-- Without this answer the cull runs blind: photos with no culling
			-- data are skipped and the rest ranked without what they lack, and
			-- the result would not say why. Whether that is good enough is the
			-- user's call, so ask instead of going on quietly.
			log:warn("Cull pre-flight check failed: " .. tostring(missingErr))
			local answer = LrDialogs.confirm(
				"Could not check the selected photos",
				"LrGeniusAI could not find out whether the selected photos are prepared for culling:\n\n"
					.. tostring(missingErr)
					.. "\n\nYou can cull anyway: photos with no culling data are then skipped, and the rest are "
					.. "ranked without the signals they are missing. Or cancel, check that the backend server "
					.. "is running (Plug-in Manager > LrGeniusAI), and try again.",
				"Cull anyway"
			)
			if answer ~= "ok" then
				return
			end
		elseif missing and #missing > 0 then
			local prepMessage, skipVerb
			if judgesMoment then
				prepMessage = string.format(
					"%d of %d selected photos are not fully prepared for this preset. Prepare them now?\n\n"
						.. "This computes the culling signals and the image analysis the moment "
						.. "(emotion, expression, action) is judged from. It takes longer than the culling "
						.. "signals alone, but no AI descriptions are generated. Without it, photos with no "
						.. "culling data are skipped and the rest are ranked without the signals they are missing.",
					#missing,
					#photoIds
				)
				skipVerb = "Cull without preparing"
			else
				-- Not only photos with no culling data: also ones prepared before a
				-- signal existed (capture time, eye and face focus), which are
				-- culled either way but ranked without it.
				prepMessage = string.format(
					"%d of %d selected photos are not fully prepared for culling. Prepare them now?\n\n"
						.. "This only computes the culling signals, so it is much faster than a full "
						.. "Analyze & Index. Without it, photos with no culling data are skipped and the rest "
						.. "are ranked without the signals they are missing (for example eye focus).",
					#missing,
					#photoIds
				)
				skipVerb = LOC("$$$/LrGeniusAI/CullTask/NeedsPrepSkip=Cull without them")
			end
			local answer = LrDialogs.confirm(
				LOC("$$$/LrGeniusAI/CullTask/NeedsPrepTitle=Some photos need preparing"),
				prepMessage,
				LOC("$$$/LrGeniusAI/CullTask/NeedsPrepPrepare=Prepare now"),
				skipVerb
			)
			if answer == "ok" then
				-- Same gate as Analyze & Index, for the same reason: the prep
				-- pass scores face quality, and for a moment preset reads the
				-- image model too. Without either it produces photos culling
				-- can only grade on technical metrics.
				if not SearchIndexAPI.confirmModelsReadyForTasks(prepTasks) then
					return
				end
				local prepScope = LrProgressScope({
					title = LOC("$$$/LrGeniusAI/CullTask/PrepProgressTitle=Preparing photos for culling..."),
					functionContext = context,
				})
				local prepared, prepErr, prepWarnings = cullPrepare(missing, photoById, prepScope, prepTasks)
				-- Cancelling the preparation stops the cull as well: it used to
				-- go straight on to cull the half-prepared selection.
				local prepCanceled = prepScope:isCanceled()
				prepScope:done()
				if prepCanceled then
					return
				end
				if prepErr then
					ErrorHandler.handleError(LOC("$$$/LrGeniusAI/CullTask/PrepErrorTitle=Preparation failed"), prepErr)
					return
				end
				if prepWarnings then
					log:warn("Cull prepare warnings: " .. prepWarnings)
					LrDialogs.message(
						LOC("$$$/LrGeniusAI/CullTask/PrepWarningTitle=Some culling signals are missing"),
						LOC(
							"$$$/LrGeniusAI/CullTask/PrepWarningMessage=Not everything could be prepared. Culling will run without what is missing.\n\n^1",
							prepWarnings
						),
						"warning"
					)
				end
				log:info("Cull prepare completed for " .. tostring(prepared) .. " photo(s)")
			end
		end

		local progressScope = LrProgressScope({
			title = LOC("$$$/LrGeniusAI/CullTask/ProgressTitle=Culling similar photos..."),
			functionContext = context,
		})
		progressScope:setPortionComplete(0, 1)

		local target = Util.cullTargetFields(options.keepMode, options.keepAmount, options.highlightsCount)
		local cullResult, err = SearchIndexAPI.cullPhotos(photoIds, {
			phash_threshold = "auto",
			clip_threshold = "auto",
			time_delta_seconds = options.timeDeltaSeconds,
			culling_preset = options.cullingPreset,
			reject_margin_scale = Util.cullRejectMarginScale(options.cullStrength),
			key_people = options.keyPeople,
			use_taste = options.useTaste,
			target_count = target.target_count,
			target_fraction = target.target_fraction,
			highlights_count = target.highlights_count,
		})
		local groups = cullResult and cullResult.groups or nil
		local summary = (cullResult and cullResult.summary) or {}

		progressScope:setPortionComplete(1, 1)
		progressScope:done()

		if err or type(groups) ~= "table" then
			ErrorHandler.handleError(
				LOC("$$$/LrGeniusAI/CullTask/ErrorTitle=Culling failed"),
				err or LOC("$$$/LrGeniusAI/CullTask/ErrorMessage=Could not create culling groups.")
			)
			return
		end

		-- Every caveat the backend raised, not just the first: a skipped photo
		-- and an unjudged moment have different fixes.
		local cullWarnings = Util.responseWarnings(cullResult)
		if #cullWarnings > 0 then
			log:warn("Culling warnings: " .. table.concat(cullWarnings, " | "))
			LrDialogs.message(
				LOC("$$$/LrGeniusAI/common/BackendWarning=Culling warning"),
				Util.formatWarningList(cullWarnings),
				"warning"
			)
		end

		if #groups == 0 then
			LrDialogs.message(
				LOC("$$$/LrGeniusAI/CullTask/NoGroupsTitle=No groups found"),
				LOC("$$$/LrGeniusAI/CullTask/NoGroupsMessage=The selected photos could not be grouped for culling."),
				"info"
			)
			return
		end

		local picksIds = {}
		local alternateIds = {}
		local rejectIds = {}
		local duplicateIds = {}
		local setIds = {}
		local nearDuplicateGroupCount = 0
		local setGroupCount = 0

		for _, group in ipairs(groups) do
			local winnerPhotoId = group["winner_photo_id"]
			local alternatePhotoIds = group["alternate_photo_ids"] or {}
			local rejectCandidatePhotoIds = group["reject_candidate_photo_ids"] or {}
			local groupType = group["group_type"]
			local groupPhotoIds = group["photo_ids"] or {}
			-- The backend flags brackets, focus stacks and panoramas as
			-- keep_all: every frame is part of one picture. It already returns
			-- an empty reject list for them, so nothing here can nominate one
			-- by accident; the collection exists so the user can see that these
			-- frames were recognised rather than just quietly not culled.
			local keepAll = group["keep_all"] == true

			-- Under a target the picks are the photos chosen across the whole
			-- selection — none of a burst, or several — not one per burst. A
			-- chosen reject candidate (the only frame of its scene) is a pick.
			local selectedPhotoIds = group["selected_photo_ids"]
			if type(selectedPhotoIds) == "table" then
				local chosen = {}
				for _, photoId in ipairs(selectedPhotoIds) do
					chosen[photoId] = true
					table.insert(picksIds, photoId)
				end
				local rejected = {}
				for _, photoId in ipairs(rejectCandidatePhotoIds) do
					rejected[photoId] = true
					if not chosen[photoId] then
						table.insert(rejectIds, photoId)
					end
				end
				for _, photoId in ipairs(groupPhotoIds) do
					if not chosen[photoId] and not rejected[photoId] then
						table.insert(alternateIds, photoId)
					end
				end
			else
				if winnerPhotoId then
					table.insert(picksIds, winnerPhotoId)
				end
				for _, photoId in ipairs(alternatePhotoIds) do
					table.insert(alternateIds, photoId)
				end
				for _, photoId in ipairs(rejectCandidatePhotoIds) do
					table.insert(rejectIds, photoId)
				end
			end
			if keepAll then
				setGroupCount = setGroupCount + 1
				for _, photoId in ipairs(groupPhotoIds) do
					table.insert(setIds, photoId)
				end
			elseif options.createDuplicatesCollection and groupType == "near_duplicate" then
				nearDuplicateGroupCount = nearDuplicateGroupCount + 1
				for _, photoId in ipairs(groupPhotoIds) do
					if photoId ~= winnerPhotoId then
						table.insert(duplicateIds, photoId)
					end
				end
			elseif groupType == "near_duplicate" then
				nearDuplicateGroupCount = nearDuplicateGroupCount + 1
			end
		end

		-- Collections are review queues, so they are filled in score order:
		-- picks and alternates best first, reject candidates worst first.
		-- Lightroom shows that order under the Custom Order sort.
		local scores = Util.cullScoresById(groups)
		picksIds = Util.cullSortByScore(picksIds, scores)
		alternateIds = Util.cullSortByScore(alternateIds, scores)
		rejectIds = Util.cullSortByScore(rejectIds, scores, true)

		-- Photo IDs the backend grouped but this catalog no longer has. They are
		-- collected rather than only logged, so the completion dialog can say
		-- how much of the selection the collections are missing (#375).
		local notInCatalog = {}
		local picksPhotos = photosFromIds(picksIds, photoById, notInCatalog)
		local alternatePhotos = photosFromIds(alternateIds, photoById, notInCatalog)
		local rejectPhotos = photosFromIds(rejectIds, photoById, notInCatalog)
		local duplicatePhotos = photosFromIds(duplicateIds, photoById, notInCatalog)
		local setPhotos = photosFromIds(setIds, photoById, notInCatalog)
		local selection = type(summary.selection) == "table" and summary.selection or nil
		local highlightPhotos =
			photosFromIds(selection and selection.highlight_photo_ids or {}, photoById, notInCatalog)

		local catalog = LrApplication.activeCatalog()
		local timestamp = LrDate.timeToW3CDate(LrDate.currentTime())
		local resultSet = nil
		local picksCollection = nil

		local cullDataByPhotoId = {}
		-- Reject candidates that had their group's strongest moment. The
		-- usable gate demoted them for a flaw no edit repairs, which is usually
		-- right, but a blurred winning goal is still the user's call to delete.
		local strongMomentRejects = 0
		for _, group in ipairs(groups) do
			local groupId = tostring(group["group_id"] or "")
			local groupPhotos = group["photos"] or {}
			for _, photoResult in ipairs(groupPhotos) do
				local photoId = photoResult["photo_id"]
				if photoId then
					local decision = Util.cullDecisionOf(photoResult)
					if
						decision == "reject_candidate"
						and Util.table_contains(photoResult["reason_codes"] or {}, "strong_moment_but_unusable")
					then
						strongMomentRejects = strongMomentRejects + 1
					end
					cullDataByPhotoId[photoId] = {
						decision = decision,
						groupId = groupId,
						groupRank = tostring(photoResult["rank"] or ""),
						score = formatMetric(photoResult["cull_score"]),
						explanation = tostring(photoResult["explanation"] or ""),
					}
				end
			end
		end

		-- `with*WriteAccessDo` returns "aborted" (without throwing) when the
		-- catalog could not be locked within the timeout, so every write block
		-- here checks its return value instead of assuming it ran.
		local metadataWrite = catalog:withPrivateWriteAccessDo(function()
			for photoId, cullData in pairs(cullDataByPhotoId) do
				local photo = photoById[photoId]
				if photo then
					photo:setPropertyForPlugin(_PLUGIN, "cullDecision", cullData.decision)
					photo:setPropertyForPlugin(_PLUGIN, "cullGroupId", cullData.groupId)
					photo:setPropertyForPlugin(_PLUGIN, "cullGroupRank", cullData.groupRank)
					photo:setPropertyForPlugin(_PLUGIN, "cullScore", cullData.score)
					photo:setPropertyForPlugin(_PLUGIN, "cullExplanation", cullData.explanation)
				end
			end
		end, Defaults.catalogWriteAccessOptions)
		local metadataAborted = metadataWrite == "aborted"
		if metadataAborted then
			log:error("Writing culling metadata was aborted: the catalog was busy")
		end

		-- Flags, stars and labels: the result in the form a photographer culls
		-- with, so the filter bar and Photo > Delete Rejected Photos work on it
		-- directly. One write-access block, so one Cmd/Ctrl+Z undoes the lot.
		-- The plan is computed first, from what the catalog holds now, so that
		-- the photographer's own flags survive a re-run.
		local flagCounts
		local flagsFailed
		if options.flagPicks or options.flagRejects or options.rateByDecision or options.labelStrongMoment then
			local current = Util.cullCurrentMarks(catalog, photoById)
			local plan
			plan, flagCounts = Util.cullFlagPlan(groups, {
				flagPicks = options.flagPicks,
				flagRejects = options.flagRejects,
				overwriteUserMarks = options.overwriteUserMarks,
				rateByDecision = options.rateByDecision,
				labelStrongMoment = options.labelStrongMoment,
			}, current)
			local hasChanges = next(plan) ~= nil
			if hasChanges then
				local ok, writeResult = LrTasks.pcall(function()
					return catalog:withWriteAccessDo("Apply culling flags and ratings", function()
						for photoId, change in pairs(plan) do
							local photo = photoById[photoId]
							if photo then
								if change.pickStatus ~= nil then
									photo:setRawMetadata("pickStatus", change.pickStatus)
								end
								if change.rating ~= nil then
									-- `false` clears: a rating of nil is "no stars".
									photo:setRawMetadata("rating", change.rating or nil)
								end
								if change.colorNameForLabel ~= nil then
									if change.colorNameForLabel then
										photo:setRawMetadata("colorNameForLabel", change.colorNameForLabel)
									else
										-- An empty label text removes the label.
										photo:setRawMetadata("label", "")
									end
								end
								if change.written ~= nil then
									-- Ownership record, in the same undo step as the marks.
									photo:setPropertyForPlugin(_PLUGIN, "cullWritten", change.written)
								end
							end
						end
					end, Defaults.catalogWriteAccessOptions)
				end)
				if not ok then
					flagsFailed = tostring(writeResult)
				elseif writeResult == "aborted" then
					flagsFailed = "the catalog was busy and the write timed out"
				end
				if flagsFailed then
					flagCounts = nil
					log:error("Applying cull flags failed: " .. flagsFailed)
				end
			end
		end

		local collectionsWrite = catalog:withWriteAccessDo("Create culling collections", function()
			resultSet = catalog:createCollectionSet(
				LOC("$$$/LrGeniusAI/CullTask/ResultSet=Culling Results @ ^1", timestamp),
				nil,
				true
			)

			local function createResultCollection(name, photos)
				local collection = catalog:createCollection(name, resultSet, false)
				if photos and #photos > 0 then
					collection:addPhotos(photos)
				end
				return collection
			end

			picksCollection = createResultCollection(LOC("$$$/LrGeniusAI/CullTask/Picks=Picks"), picksPhotos)
			createResultCollection(LOC("$$$/LrGeniusAI/CullTask/Alternates=Alternates"), alternatePhotos)
			createResultCollection(LOC("$$$/LrGeniusAI/CullTask/Rejects=Reject Candidates"), rejectPhotos)
			if options.createDuplicatesCollection then
				createResultCollection(
					LOC("$$$/LrGeniusAI/CullTask/Duplicates=Duplicates / Near Duplicates"),
					duplicatePhotos
				)
			end
			if #highlightPhotos > 0 then
				createResultCollection("Highlights", highlightPhotos)
			end
			-- Only created when something was actually detected: an empty
			-- collection on every run would train the user to ignore it.
			if #setPhotos > 0 then
				createResultCollection(
					LOC("$$$/LrGeniusAI/CullTask/Sets=Brackets / Stacks / Panoramas (keep all)"),
					setPhotos
				)
			end
		end, Defaults.catalogWriteAccessOptions)

		if collectionsWrite == "aborted" then
			ErrorHandler.handleError(
				LOC("$$$/LrGeniusAI/CullTask/ErrorTitle=Culling failed"),
				"The result collections could not be created: the catalog was busy and the write timed out. "
					.. "Nothing else was changed by this step; run the cull again."
			)
			return
		end

		if picksCollection then
			catalog:setActiveSources({ picksCollection })
			LrApplicationView.gridView()
		end

		-- The set line is appended rather than folded into the main message so
		-- that a run with no brackets or stacks reads exactly as it did before.
		local completionMessage = LOC(
			"$$$/LrGeniusAI/CullTask/CompletionMessage=Created culling collections for ^1 groups. Picks: ^2, Alternates: ^3, Reject candidates: ^4. Near-duplicate groups: ^5. Preset: ^6.",
			tostring(summary.group_count or #groups),
			tostring(summary.pick_count or #picksPhotos),
			tostring(summary.alternate_count or #alternatePhotos),
			tostring(summary.reject_candidate_count or #rejectPhotos),
			tostring(summary.near_duplicate_group_count or nearDuplicateGroupCount),
			Util.cullPresetSummary(summary, options.cullingPreset)
		)
		local setGroups = summary.intentional_set_group_count or setGroupCount
		if setGroups and setGroups > 0 then
			completionMessage = completionMessage
				.. "\n\n"
				.. LOC(
					"$$$/LrGeniusAI/CullTask/CompletionSets=^1 group(s) covering ^2 photo(s) were recognised as exposure brackets, focus stacks or panoramas. Every frame in those was kept — none was suggested for rejection.",
					tostring(setGroups),
					tostring(summary.intentional_set_photo_count or #setPhotos)
				)
		end

		local selectionLine = Util.cullSelectionLine(summary)
		if selectionLine then
			completionMessage = completionMessage .. "\n\n" .. selectionLine
		end
		local tasteChanged = tonumber(summary.taste_changed_picks)
		if tasteChanged and tasteChanged > 0 then
			completionMessage = completionMessage
				.. "\n\n"
				.. string.format(
					"Your culling style chose a different pick in %d %s.",
					tasteChanged,
					tasteChanged == 1 and "burst" or "bursts"
				)
		end
		local keyPeopleLine = Util.cullKeyPeopleLine(summary)
		if keyPeopleLine then
			completionMessage = completionMessage .. "\n\n" .. keyPeopleLine
		end

		if strongMomentRejects > 0 then
			completionMessage = completionMessage
				.. "\n\n"
				.. string.format(
					"%d reject candidate(s) had the strongest moment of their group but a technical flaw such as blur. Look at them before deleting: the reason is under 'Culling explanation' in the Metadata panel.",
					strongMomentRejects
				)
		end

		for _, line in ipairs(Util.cullFlagSummaryLines(flagCounts)) do
			completionMessage = completionMessage .. "\n\n" .. line
		end
		if flagsFailed then
			completionMessage = completionMessage
				.. "\n\n"
				.. "The flags, ratings and labels could not be written: "
				.. flagsFailed
				.. "\nThe collections above are complete; apply the flags from them by hand or run the cull again."
		end
		if metadataAborted then
			completionMessage = completionMessage
				.. "\n\n"
				.. "The culling decision, score and explanation could not be written to the Metadata panel: "
				.. "the catalog was busy and the write timed out. Run the cull again to fill them in."
		end

		-- Photos that fell out of the run rather than being culled: no usable
		-- photo ID, or an ID the catalog no longer has. The dialog used to
		-- report the groups it made and leave the difference unaccounted for
		-- (#375).
		local notInCatalogCount = 0
		for _ in pairs(notInCatalog) do
			notInCatalogCount = notInCatalogCount + 1
		end
		if photosWithoutId > 0 or notInCatalogCount > 0 then
			local reasons = {}
			if photosWithoutId > 0 then
				table.insert(reasons, tostring(photosWithoutId) .. " had no usable photo ID")
			end
			if notInCatalogCount > 0 then
				table.insert(reasons, tostring(notInCatalogCount) .. " are no longer in the catalog")
			end
			completionMessage = completionMessage
				.. "\n\n"
				.. "Not culled: "
				.. tostring(photosWithoutId + notInCatalogCount)
				.. " of the "
				.. tostring(#photosToProcess)
				.. " selected photo(s) ("
				.. table.concat(reasons, ", ")
				.. ")."
		end

		LrDialogs.message(LOC("$$$/LrGeniusAI/CullTask/CompletionTitle=Culling Complete"), completionMessage, "info")
	end)
end)
