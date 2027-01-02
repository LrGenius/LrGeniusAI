--[[
    The Search Photos dialog: semantic and metadata search over the photos LrGeniusAI
    has indexed, which can be ordered and restricted by the stored aesthetic score and genre.
    With no search term it lists the best photos by aesthetic score instead.
    "Open in Browser" hands the same search to the page of TaskSearchBrowser.lua, which previews
    every result.
]]

---
-- Lines warning that this search cannot see everything, or nil when it can.
--
-- Built before the dialog opens and shown inside it rather than as a modal of
-- its own: an empty result set is indistinguishable from an empty catalog, so
-- the caveat has to be on screen while the search is being typed — but not at
-- the cost of a click every single time.
--
-- @return string|nil Warning text, already line-broken.
--
local function buildCoverageWarning()
	local lines = {}

	-- The model first: without it the semantic half of the search returns
	-- nothing at all, which makes the coverage number below beside the point.
	local assets = SearchIndexAPI.getAssetStatus()
	if assets and type(assets.families) == "table" then
		local missing = Util.missingModelFamilies(assets.families, { "clip" })
		if #missing > 0 then
			table.insert(
				lines,
				LOC(
					'$$$/LrGeniusAI/AdvancedSearchTask/WarnModelMissing=The AI search model is not downloaded yet, so searching by subject will find nothing.\nDownload it in File > Plug-in Manager > LrGeniusAI, under "Download AI models".'
				)
			)
		end
	end

	-- One /v1/db/stats call, measured at ~95 ms over 14,000 photos, plus the
	-- catalog count the search itself already pays for further down. Cheap
	-- enough to run before every search; if it ever is not, the number it
	-- produces is the one worth waiting for.
	local stats = SearchIndexAPI.getStats()
	local catalogCount
	local okCount = LrTasks.pcall(function()
		catalogCount = #LrApplication.activeCatalog():getAllPhotos()
	end)
	if not okCount then
		catalogCount = nil
	end
	local coverage = Util.searchCoverage(stats, catalogCount)
	if coverage and coverage.outdated > 0 then
		table.insert(
			lines,
			string.format(
				'New AI search model: %d of %d photos were indexed with the previous one and cannot be found by a search yet.\nRun Library > Plug-in Extras > Tag & Describe Photos with "Enable smart photo search" again to bring them up to date.',
				coverage.outdated,
				coverage.total
			)
		)
	end
	if coverage and coverage.unindexed > 0 then
		table.insert(
			lines,
			LOC(
				'$$$/LrGeniusAI/AdvancedSearchTask/WarnUnindexed=^1 of ^2 photos have no search index yet and cannot be found by a search.\nRun Library > Plug-in Extras > Tag & Describe Photos with "Enable smart photo search" to include them.',
				tostring(coverage.unindexed),
				tostring(coverage.total)
			)
		)
	end

	if #lines == 0 then
		return nil
	end
	return table.concat(lines, "\n\n")
end

local function showAdvancedSearchDialog(ctx, coverageWarning, genres, history)
	local props = LrBinding.makePropertyTable(ctx)
	props.searchTerm = ""
	-- Scope and search-in options from prefs (persisted)
	props.searchScope = prefs.searchScope or "all"
	props.searchInSemanticSiglip = prefs.searchInSemanticSiglip ~= false
	props.searchInMetadata = prefs.searchInMetadata ~= false
	props.searchInMetadataKeywords = prefs.searchInMetadataKeywords ~= false
	props.searchInMetadataCaption = prefs.searchInMetadataCaption ~= false
	props.searchInMetadataTitle = prefs.searchInMetadataTitle ~= false
	props.searchInMetadataAltText = prefs.searchInMetadataAltText ~= false
	props.relevanceStrictness = prefs.relevanceStrictness or 50
	props.maxResults = prefs.maxResults or 300
	-- Ranking by the stored aesthetic score and genre.
	props.searchSort = prefs.searchSort or "relevance"
	props.minAestheticPosition = prefs.searchMinAestheticPosition or 0
	props.searchGenre = prefs.searchGenre or "all"

	-- "All genres" plus what the backend can name. A backend that does not
	-- know the list (older, or unreachable) gets no genre filter at all rather
	-- than one that offers genres it cannot honour.
	local genreItems = { { title = "All genres", value = "all" } }
	for _, genre in ipairs(genres or {}) do
		table.insert(genreItems, { title = tostring(genre.label or genre.id), value = tostring(genre.id) })
	end
	local hasGenres = #genreItems > 1
	if not hasGenres then
		props.searchGenre = "all"
	end

	local f = LrView.osFactory()
	local bind = LrView.bind
	local share = LrView.share

	local layout = f:column({
		spacing = f:control_spacing(),
	})

	if coverageWarning then
		-- Manual line breaks, not `wrap = true` — that property has no effect
		-- on static_text in this SDK, so a long line would run off the dialog.
		table.insert(
			layout,
			f:static_text({
				title = coverageWarning,
				text_color = LrColor(0.8, 0.5, 0),
				height_in_lines = -1,
			})
		)
		table.insert(layout, f:separator({ fill_horizontal = 1 }))
	end

	local contents = f:view({
		bind_to_object = props,
		spacing = f:control_spacing(),
		layout,
		f:column({
			spacing = f:control_spacing(),
			f:row({
				f:static_text({
					title = LOC("$$$/LrGeniusAI/AdvancedSearchTask/SearchTerm=Search Term"),
					width = share("labelWidth"),
					alignment = "right",
				}),
				-- Editable, with the earlier searches in its menu: a search is
				-- often repeated after an indexing run, and retyping it is the
				-- one part of that a machine can do.
				f:combo_box({
					value = bind("searchTerm"),
					immediate = true,
					items = Util.historyItems(history),
					width_in_chars = 40,
				}),
			}),
			f:row({
				f:static_text({
					title = LOC("$$$/LrGeniusAI/AdvancedSearchTask/SearchScope=Search Scope:"),
					width = share("labelWidth"),
					alignment = "right",
				}),
				f:popup_menu({
					value = bind("searchScope"),
					items = {
						{ title = LOC("$$$/LrGeniusAI/AdvancedSearchTask/ScopeAllPhotos=All photos"), value = "all" },
						{
							title = LOC("$$$/LrGeniusAI/AdvancedSearchTask/ScopeCurrentView=Current view"),
							value = "view",
						},
						{
							title = LOC("$$$/LrGeniusAI/AdvancedSearchTask/ScopeSelectedPhotos=Selected photos"),
							value = "selected",
						},
					},
				}),
			}),
			f:group_box({
				title = "Ranking",
				f:column({
					spacing = f:control_spacing(),
					f:row({
						f:static_text({
							title = "Sort by",
							width = share("labelWidth"),
							alignment = "right",
						}),
						f:popup_menu({
							value = bind("searchSort"),
							items = {
								{ title = "Relevance", value = "relevance" },
								{ title = "Aesthetic score", value = "aesthetic" },
								{ title = "Relevance and aesthetic score", value = "combined" },
							},
						}),
					}),
					f:row({
						f:static_text({
							title = "Minimum aesthetic score",
							width = share("labelWidth"),
							alignment = "right",
						}),
						f:slider({
							value = bind("minAestheticPosition"),
							min = 0,
							max = 18,
							integral = true,
							width = 200,
						}),
						f:static_text({
							title = bind({
								key = "minAestheticPosition",
								transform = function(value)
									return Util.minAestheticLabel(value)
								end,
							}),
							width = 40,
						}),
					}),
					f:row({
						f:static_text({
							title = "Genre",
							width = share("labelWidth"),
							alignment = "right",
						}),
						f:popup_menu({
							value = bind("searchGenre"),
							items = genreItems,
							enabled = hasGenres,
						}),
					}),
					f:row({
						f:static_text({ width = share("labelWidth") }),
						f:static_text({
							-- Manual line breaks: `wrap` has no effect on static_text.
							title = "Leave the search term empty to list the best photos\nby aesthetic score instead.",
						}),
					}),
				}),
			}),
			f:group_box({
				title = LOC("$$$/LrGeniusAI/AdvancedSearchTask/Tuning=Tuning"),
				f:column({
					spacing = f:control_spacing(),
					f:row({
						f:static_text({
							title = LOC("$$$/LrGeniusAI/AdvancedSearchTask/RelevanceStrictness=Relevance strictness"),
							width = share("labelWidth"),
							alignment = "right",
						}),
						f:slider({
							value = bind("relevanceStrictness"),
							min = 0,
							max = 100,
							integral = true,
							width = 200,
						}),
						f:static_text({
							title = bind("relevanceStrictness"),
							width = 30,
						}),
					}),
					f:row({
						f:static_text({ width = share("labelWidth") }),
						f:static_text({
							title = LOC(
								"$$$/LrGeniusAI/AdvancedSearchTask/RelevanceStrictnessHint=0 = off, 50 = moderate, 100 = strict"
							),
						}),
					}),
					f:row({
						f:static_text({
							title = LOC("$$$/LrGeniusAI/AdvancedSearchTask/MaxResults=Max results"),
							width = share("labelWidth"),
							alignment = "right",
						}),
						f:slider({
							value = bind("maxResults"),
							min = 50,
							max = 1000,
							integral = true,
							width = 200,
						}),
						f:static_text({
							title = bind("maxResults"),
							width = 40,
						}),
					}),
				}),
			}),
			f:group_box({
				title = LOC("$$$/LrGeniusAI/AdvancedSearchTask/SearchIn=Search in"),
				f:column({
					spacing = f:control_spacing(),
					f:checkbox({
						value = bind("searchInSemanticSiglip"),
						title = LOC("$$$/LrGeniusAI/AdvancedSearchTask/SearchInSemanticSiglip=Semantic (AI search)"),
					}),
					f:checkbox({
						value = bind("searchInMetadata"),
						title = LOC("$$$/LrGeniusAI/AdvancedSearchTask/SearchInMetadata=Metadata"),
					}),
					f:column({
						spacing = 2,
						fill_horizontal = 1,
						f:row({
							fill_horizontal = 1,
							f:static_text({ width = 20 }),
							f:checkbox({
								value = bind("searchInMetadataKeywords"),
								enabled = bind("searchInMetadata"),
								title = LOC("$$$/LrGeniusAI/AdvancedSearchTask/SearchInMetadataKeywords=Keywords"),
							}),
						}),
						f:row({
							f:static_text({ width = 20 }),
							f:checkbox({
								value = bind("searchInMetadataCaption"),
								enabled = bind("searchInMetadata"),
								title = LOC("$$$/LrGeniusAI/AdvancedSearchTask/SearchInMetadataCaption=Caption"),
							}),
						}),
						f:row({
							f:static_text({ width = 20 }),
							f:checkbox({
								value = bind("searchInMetadataTitle"),
								enabled = bind("searchInMetadata"),
								title = LOC("$$$/LrGeniusAI/AdvancedSearchTask/SearchInMetadataTitle=Title"),
							}),
						}),
						f:row({
							f:static_text({ width = 20 }),
							f:checkbox({
								value = bind("searchInMetadataAltText"),
								enabled = bind("searchInMetadata"),
								title = LOC("$$$/LrGeniusAI/AdvancedSearchTask/SearchInMetadataAltText=Alt text"),
							}),
						}),
					}),
				}),
			}),
		}),
	})

	local result = LrDialogs.presentModalDialog({
		title = "Search Photos",
		contents = contents,
		actionVerb = LOC("$$$/LrGeniusAI/common/Search=Search"),
		cancelVerb = LOC("$$$/LrGeniusAI/common/Cancel=Cancel"),
		-- The same search as a page with a preview of every result.
		otherVerb = "Open in Browser",
		resizable = false,
	})

	if result == "ok" or result == "other" then
		-- Persist dialog options to prefs for next time
		prefs.searchScope = props.searchScope
		prefs.searchInSemanticSiglip = props.searchInSemanticSiglip
		prefs.searchInMetadata = props.searchInMetadata
		prefs.searchInMetadataKeywords = props.searchInMetadataKeywords
		prefs.searchInMetadataCaption = props.searchInMetadataCaption
		prefs.searchInMetadataTitle = props.searchInMetadataTitle
		prefs.searchInMetadataAltText = props.searchInMetadataAltText
		prefs.relevanceStrictness = props.relevanceStrictness
		prefs.maxResults = props.maxResults
		prefs.searchSort = props.searchSort
		prefs.searchMinAestheticPosition = props.minAestheticPosition
		prefs.searchGenre = props.searchGenre
		if Util.trim(props.searchTerm or "") ~= "" then
			SearchIndexAPI.rememberSearchTerm(props.searchTerm)
		end
		props.genreItems = genreItems
		props.openInBrowser = result == "other"
		return props
	else
		return nil
	end
end

LrTasks.startAsyncTask(function()
	LrFunctionContext.callWithContext("showAdvancedSearchDialog", function(context)
		LrDialogs.attachErrorDialogToFunctionContext(context)
		-- Check server connection and health. The search model is only needed for
		-- a search by term, which is not known until the dialog has been filled in,
		-- so it is checked after it (below): ranking by aesthetic score alone works
		-- without it.
		if not Util.waitForServerDialog({}) then
			return
		end

		if prefs.searchInSemanticSiglip ~= false then
			SearchIndexAPI.prepareSearch()
		end
		local props = showAdvancedSearchDialog(
			context,
			buildCoverageWarning(),
			SearchIndexAPI.getSearchGenres(),
			SearchIndexAPI.getSearchHistory()
		)
		if props == nil then
			return
		end
		if props.openInBrowser then
			-- It reads the options just saved to prefs, and runs its own task.
			SearchBrowser.open(props.searchTerm)
			return
		end
		local hasTerm = Util.trim(props.searchTerm or "") ~= ""
		-- The full check again only when the model (or the backend) is not ready:
		-- it also asks every local AI provider for its models, which would be
		-- waiting time between the click and the results.
		if hasTerm and not SearchIndexAPI.isClipReady() and not Util.waitForServerDialog({ requireClip = true }) then
			return
		end

		local results, err
		local collectionName
		local catalog = LrApplication.activeCatalog()

		-- Determine photos to search based on scope
		local photosToSearch
		-- 'selected' matches the popup_menu value; keep 'view' as-is
		if props.searchScope == "selected" or props.searchScope == "view" then
			local status
			photosToSearch, status = PhotoSelector.getPhotosInScope(props.searchScope)
			if not photosToSearch or #photosToSearch == 0 then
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
		end -- 'all' means photosToSearch is nil, so we search everything

		-- Search by term, or, with no term, the best photos by aesthetic score.
		local searchStartedAt = LrDate.currentTime()
		log:trace(
			hasTerm and ("Performing search for: " .. props.searchTerm)
				or "Listing the best photos by aesthetic score (no search term)"
		)

		-- The search itself is one request, so there is nothing to measure and
		-- nothing to interrupt: the bar is indeterminate, and cancel is not
		-- offered (#402).
		local progressScope = LrProgressScope({
			title = "Searching...",
			functionContext = context,
		})
		progressScope:setIndeterminate()
		progressScope:setCancelable(false)
		progressScope:setCaption(hasTerm and "Searching the catalog..." or "Ranking the catalog by aesthetic score...")

		local searchOptions = {
			semanticSiglip = props.searchInSemanticSiglip,
			metadata = props.searchInMetadata,
			metadataFields = {},
			relevanceStrictness = props.relevanceStrictness,
			maxResults = props.maxResults,
		}
		-- Sort, minimum and genre; what is not set is not sent.
		local ranking = Util.searchRankingOptions({
			hasTerm = hasTerm,
			sortBy = props.searchSort,
			minAestheticPosition = props.minAestheticPosition,
			genre = props.searchGenre,
		})
		for key, value in pairs(ranking) do
			searchOptions[key] = value
		end
		if props.searchInMetadata then
			if props.searchInMetadataKeywords then
				table.insert(searchOptions.metadataFields, "flattened_keywords")
			end
			if props.searchInMetadataCaption then
				table.insert(searchOptions.metadataFields, "caption")
			end
			if props.searchInMetadataTitle then
				table.insert(searchOptions.metadataFields, "title")
			end
			if props.searchInMetadataAltText then
				table.insert(searchOptions.metadataFields, "alt_text")
			end
		end
		if #searchOptions.metadataFields == 0 and props.searchInMetadata then
			searchOptions.metadataFields = { "flattened_keywords", "alt_text", "caption", "title" }
		end
		results, err = SearchIndexAPI.searchIndex(hasTerm and props.searchTerm or nil, photosToSearch, searchOptions)
		progressScope:done()
		local elapsedMs = math.floor((LrDate.currentTime() - searchStartedAt) * 1000)
		local resCount = 0
		if type(results) == "table" then
			if results.results then
				resCount = #results.results
			else
				resCount = #results
			end
		end
		log:trace(
			"Search completed. term="
				.. tostring(props.searchTerm)
				.. " sort="
				.. tostring(ranking.sort)
				.. " results="
				.. tostring(resCount)
				.. " elapsedMs="
				.. tostring(elapsedMs)
		)
		local genreLabel = nil
		for _, item in ipairs(props.genreItems or {}) do
			if item.value == props.searchGenre and item.value ~= "all" then
				genreLabel = item.title
			end
		end
		collectionName = Util.searchCollectionName({
			term = props.searchTerm,
			maxResults = props.maxResults,
			sort = ranking.sort,
			minAesthetic = ranking.minAesthetic,
			genreLabel = genreLabel,
			time = LrDate.timeToW3CDate(LrDate.currentTime()),
		})

		if err then
			ErrorHandler.handleError(LOC("$$$/LrGeniusAI/AdvancedSearchTask/SearchError=Search failed"), err)
			return
		end

		if results and results.warning then
			LrDialogs.message(LOC("$$$/LrGeniusAI/common/BackendWarning=Search warning"), results.warning, "warning")
		end

		local finalResults = {}
		if type(results) == "table" then
			if results.results and type(results.results) == "table" then
				finalResults = results.results
			else
				finalResults = results
			end
		end

		if #finalResults == 0 then
			LrDialogs.message(
				LOC("$$$/LrGeniusAI/AdvancedSearchTask/noResults=No Results"),
				LOC("$$$/LrGeniusAI/AdvancedSearchTask/noResultsMessage=No photos found matching the criteria."),
				"info"
			)
			return
		end

		-- Build a list of photo IDs once and resolve them in batch for better performance.
		local resolveStartedAt = LrDate.currentTime()
		local photoIds = {}
		local seenIds = {}
		local rowsWithoutId = 0
		for _, result in ipairs(finalResults) do
			if type(result) == "table" then
				local resultPhotoId = result.photo_id or result.uuid
				if resultPhotoId then
					-- The same photo can come back more than once; counting it
					-- twice would hide the rows that were really dropped.
					if not seenIds[resultPhotoId] then
						seenIds[resultPhotoId] = true
						table.insert(photoIds, resultPhotoId)
					end
				else
					rowsWithoutId = rowsWithoutId + 1
					log:warn("Semantic search: result row without a photo ID; skipping it.")
				end
			end
		end

		if #photoIds == 0 then
			LrDialogs.message(
				LOC("$$$/LrGeniusAI/AdvancedSearchTask/noResults=No Results"),
				LOC("$$$/LrGeniusAI/AdvancedSearchTask/noResultsMessage=No photos found matching the criteria."),
				"info"
			)
			return
		end

		local photos = SearchIndexAPI.findPhotosByPhotoIds(photoIds)
		local resolveElapsedMs = math.floor((LrDate.currentTime() - resolveStartedAt) * 1000)
		log:trace(
			"Semantic search: resolved photos from IDs. ids="
				.. tostring(#photoIds)
				.. " resolved="
				.. tostring(photos and #photos or 0)
				.. " elapsedMs="
				.. tostring(resolveElapsedMs)
		)

		-- What the finished collection will be missing. "Search Completed" on
		-- its own left the rows dropped here to the log (#375).
		local missingFromResults = {}
		if rowsWithoutId > 0 then
			table.insert(missingFromResults, tostring(rowsWithoutId) .. " result row(s) carried no photo ID")
		end
		local missingFromCatalog = #photoIds - (photos and #photos or 0)
		local cleanupStarted = false
		if missingFromCatalog > 0 then
			table.insert(
				missingFromResults,
				tostring(missingFromCatalog) .. " matched photo(s) are not in the current catalog"
			)
			-- The search is scoped to this catalog, so these are photos it
			-- indexed and no longer has: deleted ones the cleanup has not
			-- caught up with yet.
			cleanupStarted = IndexCleanup.requestSoon()
		end
		if #missingFromResults > 0 then
			LrDialogs.message(
				"Search Results Are Incomplete",
				"The collection does not hold every photo the search matched: "
					.. table.concat(missingFromResults, "; ")
					.. "."
					.. (
						cleanupStarted
							and "\n\nPhotos deleted from Lightroom are taken out of the search index now, in the background."
						or ""
					),
				"warning"
			)
		end

		if photos and #photos > 0 then
			local collectionSet = nil
			local collection = nil
			local collectionStartedAt = LrDate.currentTime()

			catalog:withWriteAccessDo("Create Collection Set", function()
				collectionSet = catalog:createCollectionSet(
					LOC("$$$/LrGeniusAI/AdvancedSearchTask/collectionSetName=Search Results"),
					nil,
					true
				)
			end, Defaults.catalogWriteAccessOptions)

			if collectionSet == nil then
				ErrorHandler.handleError(
					LOC("$$$/LrGeniusAI/AdvancedSearchTask/collectionSetErrorTitle=Collection Set Error"),
					LOC(
						"$$$/LrGeniusAI/AdvancedSearchTask/collectionSetErrorMessage=Failed to create or find collection set for search results."
					)
				)
				return
			end

			catalog:withWriteAccessDo("Create Collection", function()
				collection = catalog:createCollection(collectionName, collectionSet, false)
			end, Defaults.catalogWriteAccessOptions)

			if collection == nil then
				ErrorHandler.handleError(
					LOC("$$$/LrGeniusAI/AdvancedSearchTask/collectionErrorTitle=Collection Error"),
					LOC(
						"$$$/LrGeniusAI/AdvancedSearchTask/collectionErrorMessage=Failed to create collection for search results."
					)
				)
				return
			end

			local addWrite = catalog:withWriteAccessDo("Add Photos to Collection", function()
				collection:addPhotos(photos)
				catalog:setActiveSources({ collection })
				LrApplicationView.gridView()
			end, Defaults.catalogWriteAccessOptions)
			-- "aborted" (the catalog stayed busy past the timeout) is returned,
			-- not thrown: the collection exists but is empty, and the search
			-- used to end with no dialog at all.
			if addWrite == "aborted" then
				ErrorHandler.handleError(
					"Could not add the results to the collection",
					'The catalog was busy and the write timed out, so "'
						.. collectionName
						.. '" is empty. Run the search again.'
				)
				return
			end

			local collectionElapsedMs = math.floor((LrDate.currentTime() - collectionStartedAt) * 1000)
			log:trace(
				"Semantic search: collection created and photos added. count="
					.. tostring(#photos)
					.. " elapsedMs="
					.. tostring(collectionElapsedMs)
			)

			if collection == nil then
				ErrorHandler.handleError(
					LOC("$$$/LrGeniusAI/AdvancedSearchTask/collectionErrorTitle=Collection Error"),
					LOC(
						"$$$/LrGeniusAI/AdvancedSearchTask/collectionErrorMessage=Failed to create collection for search results."
					)
				)
			elseif #collection:getPhotos() > 0 then
				LrDialogs.messageWithDoNotShow({
					message = LOC("$$$/LrGeniusAI/AdvancedSearchTask/successTitle=Search Completed"),
					info = LOC(
						"$$$/LrGeniusAI/AdvancedSearchTask/sortOrder=Please set the sort order to 'Custom Order' to see the results in the correct order."
					),
					actionPrefKey = "LrGeniusAI_AdvancedSearch_SortOrder",
				})
			end
		else
			LrDialogs.message(
				LOC("$$$/LrGeniusAI/AdvancedSearchTask/noResults=No Results"),
				LOC("$$$/LrGeniusAI/AdvancedSearchTask/noResultsMessage=No photos found matching the criteria."),
				"info"
			)
		end
	end)
end)
