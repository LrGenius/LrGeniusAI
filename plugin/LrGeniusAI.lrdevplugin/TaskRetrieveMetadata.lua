-- TaskRetrieveMetadata.lua
-- Retrieves stored metadata from the backend and writes them to the Lightroom catalog.
-- Allows user to select which data fields to transfer and optionally validate before applying.

---
-- Shows the configuration dialog for metadata retrieval.
-- @param ctx The LrFunctionContext for the dialog.
-- @return table with configuration options or nil if canceled.
--
local function showRetrieveMetadataDialog(ctx)
	local f = LrView.osFactory()
	local bind = LrView.bind
	local share = LrView.share

	local props = LrBinding.makePropertyTable(ctx)

	-- Scope settings
	props.scope = prefs.retrieveMetadataScope or "selected"

	-- Data fields to retrieve and apply
	props.applyKeywords = prefs.applyKeywords ~= false -- default true
	props.applyTitle = prefs.applyTitle ~= false -- default true
	props.applyCaption = prefs.applyCaption ~= false -- default true
	props.applyAltText = prefs.applyAltText ~= false -- default true
	props.applyCustomFields = prefs.applyCustomFields ~= false -- default true
	props.useTopLevelKeyword = prefs.useTopLevelKeyword ~= false -- default true
	props.topLevelKeyword = prefs.topLevelKeyword or "LrGeniusAI"

	-- Validation option
	props.enableValidation = prefs.retrieveEnableValidation or false
	props.appendMetadata = prefs.retrieveAppendMetadata or false

	local scopeItems = {
		{ title = LOC("$$$/LrGeniusAI/Scope/Selected=Selected Photos"), value = "selected" },
		{ title = LOC("$$$/LrGeniusAI/Scope/View=Current View"), value = "view" },
		{ title = LOC("$$$/LrGeniusAI/Scope/All=All Photos"), value = "all" },
	}

	local dialogView = f:column({
		bind_to_object = props,
		spacing = f:control_spacing(),

		-- Scope Selection
		f:group_box({
			title = LOC("$$$/LrGeniusAI/RetrieveMetadata/Scope=Photo Selection"),
			fill_horizontal = 1,
			f:row({
				f:static_text({
					title = LOC("$$$/LrGeniusAI/RetrieveMetadata/ScopeLabel=Apply to:"),
					width = share("labelWidth"),
				}),
				f:popup_menu({
					value = bind("scope"),
					items = scopeItems,
					fill_horizontal = 1,
				}),
			}),
		}),

		-- Data Fields to Apply
		f:group_box({
			title = LOC("$$$/LrGeniusAI/RetrieveMetadata/DataFields=Data Fields to Apply"),
			fill_horizontal = 1,
			f:column({
				spacing = f:control_spacing(),
				f:checkbox({
					value = bind("applyKeywords"),
					title = LOC("$$$/LrGeniusAI/RetrieveMetadata/Keywords=Keywords"),
				}),
				f:checkbox({
					value = bind("applyTitle"),
					title = LOC("$$$/LrGeniusAI/RetrieveMetadata/Title=Title"),
				}),
				f:checkbox({
					value = bind("applyCaption"),
					title = LOC("$$$/LrGeniusAI/RetrieveMetadata/Caption=Caption"),
				}),
				f:checkbox({
					value = bind("applyAltText"),
					title = LOC("$$$/LrGeniusAI/RetrieveMetadata/AltText=Alt Text"),
				}),
				f:checkbox({
					value = bind("applyCustomFields"),
					title = "Custom fields",
				}),
			}),
		}),

		-- Validation Option
		f:group_box({
			title = LOC("$$$/LrGeniusAI/RetrieveMetadata/Validation=Validation"),
			fill_horizontal = 1,
			f:checkbox({
				value = bind("enableValidation"),
				title = LOC("$$$/LrGeniusAI/RetrieveMetadata/EnableValidation=Review data before applying to catalog"),
			}),
		}),

		-- Append metadata option
		f:group_box({
			title = LOC("$$$/LrGeniusAI/RetrieveMetadata/AppendOption=Apply Options"),
			fill_horizontal = 1,
			f:checkbox({
				value = bind("appendMetadata"),
				title = LOC(
					"$$$/LrGeniusAI/RetrieveMetadata/AppendMetadata=Append metadata (do not overwrite existing)"
				),
			}),
		}),

		-- Keyword Option
		f:group_box({
			title = LOC(
				"$$$/LrGeniusAI/RetrieveMetadata/UseTopLevelKeyword=Use top-level keyword for applied keywords"
			),
			fill_horizontal = 1,
			f:row({
				f:checkbox({
					value = bind("useTopLevelKeyword"),
				}),
				f:combo_box({
					value = bind("topLevelKeyword"),
					immediate = true,
					-- Shares its history with Analyze & Index: it is the same
					-- keyword, and both dialogs write the same preference.
					items = Util.historyItems(prefs.topLevelKeywordHistory, prefs.knownTopLevelKeywords),
					width_in_chars = 20,
					enabled = bind("useTopLevelKeyword"),
				}),
			}),
		}),
	})

	local result = LrDialogs.presentModalDialog({
		title = LOC("$$$/LrGeniusAI/RetrieveMetadata/DialogTitle=Retrieve Metadata from Backend"),
		contents = dialogView,
		actionVerb = LOC("$$$/LrGeniusAI/RetrieveMetadata/ActionVerb=Retrieve"),
	})

	if result == "ok" then
		-- Save preferences
		prefs.retrieveMetadataScope = props.scope
		prefs.applyKeywords = props.applyKeywords
		prefs.applyTitle = props.applyTitle
		prefs.applyCaption = props.applyCaption
		prefs.applyAltText = props.applyAltText
		prefs.applyCustomFields = props.applyCustomFields
		prefs.retrieveEnableValidation = props.enableValidation
		prefs.retrieveAppendMetadata = props.appendMetadata
		prefs.useTopLevelKeyword = props.useTopLevelKeyword
		prefs.topLevelKeyword = props.topLevelKeyword
		if props.useTopLevelKeyword then
			prefs.topLevelKeywordHistory =
				Util.pushHistory(prefs.topLevelKeywordHistory, props.topLevelKeyword, Defaults.inputHistoryLength)
		end

		return {
			scope = props.scope,
			applyKeywords = props.applyKeywords,
			applyTitle = props.applyTitle,
			applyCaption = props.applyCaption,
			applyAltText = props.applyAltText,
			applyCustomFields = props.applyCustomFields,
			enableValidation = props.enableValidation,
			appendMetadata = props.appendMetadata,
			useTopLevelKeyword = props.useTopLevelKeyword,
			topLevelKeyword = props.topLevelKeyword,
		}
	else
		return nil
	end
end

---
-- Main task function.
--
LrTasks.startAsyncTask(function()
	LrFunctionContext.callWithContext("retrieveMetadataTask", function(ctx)
		LrDialogs.attachErrorDialogToFunctionContext(ctx)
		-- Check server connection
		if not Util.waitForServerDialog() then
			return
		end

		-- Show configuration dialog
		local options = showRetrieveMetadataDialog(ctx)
		if not options then
			log:info("Retrieve metadata task canceled by user")
			return
		end

		-- Read whether or not the answers are to be written: the photos' stored
		-- keywords contain the fields' keywords too, and those must not come
		-- back from there.
		local sets, setsErr = SearchIndexAPI.getCustomFieldSets()
		if not sets then
			ErrorHandler.handleError("The custom fields could not be loaded", setsErr)
			return
		end
		local customFieldOptions = {
			fields = CustomFields.allFields(sets),
			-- Retrieving writes what the index has, whichever run it is from.
			force = true,
			useTopLevelKeyword = options.useTopLevelKeyword,
			topLevelKeyword = options.topLevelKeyword,
			keywordSessionCache = {},
		}

		-- Created before the scope is resolved, not after. Collecting the "all"
		-- scope walks the whole catalog, and with the scope created afterwards
		-- Lightroom showed nothing at all while it did — indistinguishable from
		-- the command having been ignored.
		local progressScope = LrProgressScope({
			title = LOC("$$$/LrGeniusAI/RetrieveMetadata/ProgressTitle=Retrieving Metadata from Backend"),
		})
		progressScope:setCaption(LOC("$$$/LrGeniusAI/RetrieveMetadata/CollectingPhotos=Collecting photos..."))

		-- Get photos based on scope
		local photos = PhotoSelector.getPhotosInScope(options.scope)
		if not photos or #photos == 0 then
			progressScope:done()
			LrDialogs.message(
				LOC("$$$/LrGeniusAI/RetrieveMetadata/NoPhotos=No Photos"),
				LOC("$$$/LrGeniusAI/RetrieveMetadata/NoPhotosMessage=No photos found in the selected scope."),
				"info"
			)
			return
		end

		log:info(string.format("Starting metadata retrieval for %d photos", #photos))

		local successCount = 0
		local skipCount = 0
		local errorCount = 0
		local errorMessages = {}
		local backendWarnings = {}
		local skipValidation = false
		local canceled = false

		for i, photo in ipairs(photos) do
			if progressScope:isCanceled() then
				log:info("Retrieve metadata task canceled by user")
				canceled = true
				break
			end

			local fileName = photo:getFormattedMetadata("fileName")
			progressScope:setPortionComplete(i - 1, #photos)
			progressScope:setCaption(
				string.format(
					LOC("$$$/LrGeniusAI/RetrieveMetadata/Processing=Processing %s (%d of %d)"),
					fileName,
					i,
					#photos
				)
			)

			local photoId, photoIdErr = SearchIndexAPI.getPhotoIdForPhoto(photo)
			if photoId then
				-- Retrieve data from backend
				log:trace("Retrieving data for photo_id: " .. photoId)
				local retrievedData, err = SearchIndexAPI.getPhotoData(photoId)

				log:trace("Retrieved data: " .. Util.dumpTable(retrievedData))

				-- Only ping once the real request has already failed at the
				-- transport level. This used to run before every photo, which
				-- doubled the round trips for the whole run in order to answer
				-- a question that only matters when something went wrong.
				if err and not SearchIndexAPI.pingServer() then
					-- Told in the report below, with the photos it cost: the run
					-- must not end as "Successfully retrieved".
					log:error("Backend server unreachable during metadata retrieval")
					local left = #photos - i + 1
					errorCount = errorCount + left
					table.insert(
						errorMessages,
						1,
						"The backend server stopped answering, so "
							.. tostring(left)
							.. " photo(s) were not processed. Check that it is running (Plug-in Manager > LrGeniusAI), then try again."
					)
					break
				end

				if err then
					log:error("Error retrieving metadata for " .. fileName .. ": " .. tostring(err))
					table.insert(errorMessages, fileName .. ": " .. tostring(err))
					errorCount = errorCount + 1
				elseif retrievedData and retrievedData.status == "success" then
					if retrievedData.warning then
						table.insert(backendWarnings, fileName .. ": " .. tostring(retrievedData.warning))
					end
					if retrievedData.metadata then
						retrievedData.metadata.keywords = CustomFields.withoutFieldKeywords(
							retrievedData.metadata.keywords,
							customFieldOptions.fields
						)
					end
					-- Validate if requested and not skipped
					local shouldApply = true
					local validatedData = nil
					local result = nil
					if options.enableValidation and not skipValidation then
						if options.applyCustomFields then
							options.customFieldLines = CustomFields.lines(
								(
									MetadataManager.planCustomFields(
										photo,
										retrievedData.custom_fields,
										customFieldOptions
									)
								)
							)
						end
						result, validatedData = MetadataManager.showValidationDialog(ctx, photo, retrievedData, options)

						if result == "ok" then
							if validatedData ~= nil and validatedData.skipFromHere then
								skipValidation = true
							end
						elseif result == "other" then
							skipCount = skipCount + 1
							shouldApply = false
							validatedData = nil
							-- Clear only metadata so the photo stays in the index and can be regenerated later
							local hasAnswers = next(retrievedData.custom_fields or {}) ~= nil
							SearchIndexAPI.removePhotoMetadata(
								photoId,
								TextGaps.discarded(retrievedData, true, true, hasAnswers)
							)
							local rejected, rejectErr =
								Util.addPhotoToRejectedDescriptionsCollection(photo, Defaults.catalogWriteAccessOptions)
							if not rejected then
								table.insert(
									backendWarnings,
									fileName
										.. ': not added to "Rejected AI Descriptions": '
										.. tostring(rejectErr)
										.. ". Add it to the collection by hand if you want to find it there."
								)
							end
						else
							-- Validation canceled
							canceled = true
							break
						end
					end

					-- Apply metadata
					if shouldApply then
						local metadataWarnings =
							MetadataManager.applyMetadata(photo, retrievedData, validatedData, options)
						for _, warning in ipairs(metadataWarnings or {}) do
							table.insert(backendWarnings, fileName .. ": " .. warning)
						end
						if options.applyCustomFields and (validatedData == nil or validatedData.saveCustomFields) then
							local fieldWarnings = MetadataManager.applyCustomFields(
								photo,
								retrievedData.custom_fields,
								customFieldOptions
							)
							for _, warning in ipairs(fieldWarnings) do
								table.insert(backendWarnings, fileName .. ": " .. warning)
							end
						end
						-- Species rides along, but only into the metadata
						-- fields: this is the path that backfills photos
						-- identified before a field existed (the iNaturalist
						-- and Wikipedia links, most recently). Keywords stay
						-- off — retrieving stored metadata should not reshape
						-- the catalog's keyword tree behind the user's back.
						--
						-- `validatedData` is nil whenever no dialog was shown,
						-- which is the case that must still write; when one
						-- was shown, it carries the user's answer (#327).
						if validatedData == nil or validatedData.saveSpecies then
							local speciesWarnings = MetadataManager.applySpecies(photo, retrievedData.species, {
								applySpeciesKeywords = false,
							})
							for _, warning in ipairs(speciesWarnings or {}) do
								table.insert(backendWarnings, fileName .. ": " .. warning)
							end
						end
						-- Score and genre are model output, not text the user can
						-- reword, so they are written whenever the photo has them.
						local _, aestheticWarning = MetadataManager.applyAesthetic(photo, retrievedData.aesthetic)
						if aestheticWarning then
							table.insert(backendWarnings, fileName .. ": " .. aestheticWarning)
						end
						successCount = successCount + 1
						log:trace("Metadata applied successfully for photo: " .. fileName)

						-- Overwrite with validated data if any
						if result ~= nil and result == "ok" then
							local importFailed =
								select(3, SearchIndexAPI.importMetadataFromCatalog({ photo }, progressScope, false))
							if importFailed and importFailed > 0 then
								table.insert(
									backendWarnings,
									fileName .. ": the search index could not be updated with the validated metadata."
								)
							end
						end
					end
				else
					log:warn("No data found in backend for photo: " .. fileName)
					table.insert(
						errorMessages,
						fileName .. ": " .. LOC("$$$/LrGeniusAI/RetrieveMetadata/ErrorNoData=No data found")
					)
					errorCount = errorCount + 1
				end
			else
				log:warn("Photo has no usable photo_id, skipping: " .. fileName .. " (" .. tostring(photoIdErr) .. ")")
				table.insert(errorMessages, fileName .. ": " .. tostring(photoIdErr))
				errorCount = errorCount + 1
			end
		end

		progressScope:done()

		if errorCount > 0 or #backendWarnings > 0 then
			local uniqueErrors = {}
			local errorList = {}
			for _, msg in ipairs(errorMessages) do
				if not uniqueErrors[msg] then
					uniqueErrors[msg] = true
					table.insert(errorList, "- " .. msg)
					if #errorList >= 5 then
						break
					end
				end
			end

			local combinedReport = LOC(
				"$$$/LrGeniusAI/RetrieveMetadata/Summary=Retrieved metadata for ^1 photo(s).",
				tostring(successCount)
			)
			if skipCount > 0 then
				combinedReport = combinedReport
					.. "\n"
					.. LOC("$$$/LrGeniusAI/common/Skipped=Skipped: ^1", tostring(skipCount))
			end
			if errorCount > 0 then
				combinedReport = combinedReport
					.. "\n"
					.. LOC("$$$/LrGeniusAI/common/Errors=Errors: ^1", tostring(errorCount))
			end

			if #errorList > 0 then
				combinedReport = combinedReport
					.. "\n\n"
					.. LOC("$$$/LrGeniusAI/common/ErrorDetails=Error details:")
					.. "\n"
					.. table.concat(errorList, "\n")
				if #errorMessages > 5 then
					combinedReport = combinedReport
						.. "\n"
						.. LOC("$$$/LrGeniusAI/common/MoreErrors=... and ^1 more errors", tostring(#errorMessages - 5))
				end
			end

			if #backendWarnings > 0 then
				combinedReport = combinedReport
					.. "\n\n"
					.. LOC("$$$/LrGeniusAI/common/BackendWarnings=Warnings:")
					.. "\n"
				for i = 1, math.min(5, #backendWarnings) do
					combinedReport = combinedReport .. "- " .. backendWarnings[i] .. "\n"
				end
				if #backendWarnings > 5 then
					combinedReport = combinedReport
						.. LOC(
							"$$$/LrGeniusAI/common/MoreWarnings=... and ^1 more warnings",
							tostring(#backendWarnings - 5)
						)
				end
			end

			if canceled then
				combinedReport = combinedReport .. "\n\n" .. "Canceled before all photos were processed."
			end

			local completionTitle = LOC("$$$/LrGeniusAI/RetrieveMetadata/CompletionTitle=Metadata Retrieval Completed")
			if errorCount > 0 then
				ErrorHandler.handleError(completionTitle, combinedReport)
			else
				-- Warnings only: the metadata was retrieved. The error modal is
				-- titled "Error" and offers "Generate report", which is the wrong
				-- thing to hand someone whose run worked (#375).
				LrDialogs.message(completionTitle, combinedReport, "warning")
			end
		else
			local summary = LOC(
				"$$$/LrGeniusAI/RetrieveMetadata/SuccessSummary=Successfully retrieved metadata for ^1 photo(s).\nSkipped: ^2",
				tostring(successCount),
				tostring(skipCount)
			)
			if canceled then
				summary = summary .. "\n\n" .. "Canceled before all photos were processed."
			end
			LrDialogs.message(LOC("$$$/LrGeniusAI/RetrieveMetadata/SuccessTitle=Metadata Retrieval"), summary, "info")
		end

		log:info(
			string.format(
				"Retrieve metadata task complete. Success: %d, Skipped: %d, Errors: %d",
				successCount,
				skipCount,
				errorCount
			)
		)
	end)
end)
