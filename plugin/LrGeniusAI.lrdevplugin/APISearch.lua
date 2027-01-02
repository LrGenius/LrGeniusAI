-- Search and Find Similar Photos.
-- Part of SearchIndexAPI; the request code it uses is in APISearchIndex.lua.

-- `quality_sort` used to be the second parameter. `/search` never read it —
-- it was the wire half of a "prettiest / ugliest" feature that had no UI
-- either — so it is gone rather than left as a field the backend ignores.
function SearchIndexAPI.searchIndex(searchTerm, photosToSearch, searchOptions)
	local hasTerm = type(searchTerm) == "string" and searchTerm ~= ""
	local params = {
		-- Optional: without one the backend answers "the best N" by aesthetic score.
		term = hasTerm and searchTerm or nil,
	}
	local cid = SearchIndexAPI.catalogIdForRequests()
	if cid then
		params.catalog_id = cid
	end

	local url = SearchIndexAPI.url("SEARCH")

	-- Build search_sources for API (snake_case). If searchOptions is nil, backend uses defaults.
	local search_sources = nil
	local relevance_strictness = nil
	local max_results = nil
	-- Ranking: `sort`, `minAesthetic`, `genres`, `aestheticWeight` (see
	-- Util.searchRankingOptions). Absent keys are simply not sent.
	local ranking = nil
	if searchOptions then
		search_sources = {
			semantic_siglip = searchOptions.semanticSiglip ~= false,
			metadata = searchOptions.metadata ~= false,
			metadata_fields = searchOptions.metadataFields or { "flattened_keywords", "alt_text", "caption", "title" },
		}
		relevance_strictness = searchOptions.relevanceStrictness
		max_results = searchOptions.maxResults
		if
			searchOptions.sort
			or searchOptions.minAesthetic
			or searchOptions.genres
			or searchOptions.aestheticWeight
		then
			ranking = {
				sort = searchOptions.sort,
				min_aesthetic = searchOptions.minAesthetic,
				genres = searchOptions.genres,
				aesthetic_weight = searchOptions.aestheticWeight,
			}
		end
	end

	local function addTuning(body)
		if search_sources then
			body.search_sources = search_sources
		end
		if relevance_strictness ~= nil then
			body.relevance_strictness = relevance_strictness
		end
		if max_results ~= nil then
			body.max_results = max_results
		end
		if ranking then
			for key, value in pairs(ranking) do
				body[key] = value
			end
		end
		return body
	end

	if photosToSearch and #photosToSearch > 0 then
		-- Perform a scoped search via POST
		local photoIds, idErr = SearchIndexAPI.getPhotoIdsForPhotos(photosToSearch)
		if not photoIds then
			return nil, "Could not resolve photo identity for search: " .. tostring(idErr)
		end

		local body = addTuning({
			term = hasTerm and searchTerm or nil,
			photo_ids = photoIds,
			catalog_id = SearchIndexAPI.catalogIdForRequests(),
		})
		log:trace("Searching index via POST (scoped): " .. url)
		return SearchIndexAPI._request("POST", url, body)
	else
		-- Global search: use POST when search_sources or tuning params are provided so we can send JSON body
		if search_sources or relevance_strictness ~= nil or max_results ~= nil or ranking or not hasTerm then
			local body =
				addTuning({ term = hasTerm and searchTerm or nil, catalog_id = SearchIndexAPI.catalogIdForRequests() })
			log:trace("Searching index via POST (global with options): " .. url)
			return SearchIndexAPI._request("POST", url, body)
		end
		local getUrl = SearchIndexAPI._buildUrlWithParams(url, params)
		log:trace("Searching index via GET (global): " .. getUrl)
		return SearchIndexAPI._request("GET", getUrl)
	end
end

---
-- Tells the backend that a search by term is likely soon, so that it loads the
-- search model while the user is still typing. Returns at once; runs in its
-- own task.
--
-- A failure is only logged: nothing was asked for yet, and the search itself
-- loads the model again and reports what is wrong.
--
function SearchIndexAPI.prepareSearch()
	LrTasks.startAsyncTask(function()
		local _, err = SearchIndexAPI._request("POST", SearchIndexAPI.url("SEARCH_PREPARE"), {})
		if err then
			log:warn("Could not prepare the search model: " .. tostring(err))
		end
	end)
end

---
-- The last search terms, newest first. The backend keeps them, for the dialog
-- and the browser page alike. Terms the plug-in still has in its own settings,
-- from before that, are handed over once.
--
-- A failure is only logged: the dialog then opens without suggestions, and the
-- search itself reports a backend that does not answer.
--
-- @return table List of terms, possibly empty.
--
function SearchIndexAPI.getSearchHistory()
	local url = SearchIndexAPI.url("SEARCH_HISTORY")
	local old = prefs.searchHistory
	local handOver = type(old) == "table" and #old > 0
	local result, err
	if handOver then
		result, err = SearchIndexAPI._request("POST", url, { terms = old })
	else
		result, err = SearchIndexAPI._request("GET", url)
	end
	if err or type(result) ~= "table" or type(result.terms) ~= "table" then
		log:warn("Could not read the search history: " .. tostring(err))
		return handOver and old or {}
	end
	if handOver then
		prefs.searchHistory = nil
	end
	return result.terms
end

---
-- Puts a term at the top of the search history. Returns at once; runs in its
-- own task. A failure is only logged, as in getSearchHistory.
--
function SearchIndexAPI.rememberSearchTerm(term)
	LrTasks.startAsyncTask(function()
		local _, err = SearchIndexAPI._request("POST", SearchIndexAPI.url("SEARCH_HISTORY"), { term = term })
		if err then
			log:warn("Could not save the search term: " .. tostring(err))
		end
	end)
end

---
-- The genres a search can be restricted to, from the classifier's own list.
--
-- @return table|nil `{ { id = "macro", label = "Macro" }, ... }` — `other` last — or nil
--   when the backend is older than the endpoint or unreachable (the dialog then
--   offers no genre filter rather than a made-up one).
-- @return string|nil The error, when there is one.
--
function SearchIndexAPI.getSearchGenres()
	local result, err = SearchIndexAPI._request("GET", SearchIndexAPI.url("SEARCH_GENRES"))
	if err then
		log:warn("Could not read the genre list: " .. tostring(err))
		return nil, err
	end
	if type(result) ~= "table" or type(result.genres) ~= "table" then
		return nil, "unexpected answer"
	end
	return result.genres
end

---
-- Find photos similar to the given photo by perceptual hash (and optionally CLIP).
-- @param photoId string Reference photo ID (must be indexed with phash).
-- @param options table Optional: scope_photo_ids (table), max_results (number), phash_max_hamming (number), use_clip (boolean), catalog_id (string).
-- @return table|nil { results = { { photo_id, phash_distance, clip_distance }, ... } }, or nil, err
--
function SearchIndexAPI.findSimilarImages(photoId, options)
	if not photoId or type(photoId) ~= "string" or photoId:match("^%s*$") then
		return nil, "photo_id required"
	end
	options = options or {}
	local body = {
		photo_id = photoId,
		max_results = options.max_results or 100,
		phash_max_hamming = options.phash_max_hamming or 10,
		use_clip = options.use_clip ~= false,
		similarity_mode = options.similarity_mode or "phash",
	}
	if options.scope_photo_ids and type(options.scope_photo_ids) == "table" and #options.scope_photo_ids > 0 then
		body.scope_photo_ids = options.scope_photo_ids
	end
	local cid = SearchIndexAPI.catalogIdForRequests()
	if cid then
		body.catalog_id = cid
	end
	log:info(
		"findSimilarImages: photo_id=%s max_results=%s phash_max_hamming=%s scope=%s",
		photoId,
		body.max_results,
		body.phash_max_hamming,
		body.scope_photo_ids and (#body.scope_photo_ids .. " ids") or "all"
	)
	local result, err = SearchIndexAPI._request("POST", SearchIndexAPI.url("FIND_SIMILAR"), body, 120)
	if err then
		log:error("findSimilarImages failed: " .. tostring(err))
		return nil, err
	end
	local count = (result and result.results and #result.results) or 0
	log:info("findSimilarImages: got %s similar photo(s)", count)
	return result
end
