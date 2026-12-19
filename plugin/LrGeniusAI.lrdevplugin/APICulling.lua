-- Culling: burst groups, ranking, and the learned culling style.
-- Part of SearchIndexAPI; the request code it uses is in APISearchIndex.lua.

function SearchIndexAPI.groupSimilarPhotos(photoIds, options)
	options = options or {}
	if type(photoIds) ~= "table" or #photoIds == 0 then
		return nil, "photo_ids required"
	end

	local body = {
		photo_ids = photoIds,
		phash_threshold = options.phash_threshold or "auto",
		clip_threshold = options.clip_threshold or "auto",
		time_delta_seconds = options.time_delta_seconds or 2,
		culling_preset = options.culling_preset or "default",
	}

	local result, err = SearchIndexAPI._request("POST", SearchIndexAPI.url("GROUP_SIMILAR"), body, 300)
	if err then
		log:error("groupSimilarPhotos failed: " .. tostring(err))
		return nil, err
	end
	return result
end

---
-- Groups and ranks photos for culling.
--
-- Each returned group carries `keep_all` (boolean) and `intentional_set`
-- ("bracket" | "focus_stack" | "panorama" | null). A keep-all group is an
-- exposure bracket, focus stack or panorama — one picture spread across several
-- frames — and the backend guarantees its `reject_candidate_photo_ids` is
-- empty. Branch on `keep_all`, not on `group_type`: the type field gained new
-- values and an older client would treat an unfamiliar one as an ordinary
-- group.
--
-- `summary` additionally reports `intentional_set_group_count` and
-- `intentional_set_photo_count`.
--
-- `warning` is every caveat for the run in one string, or nil: photos never
-- analyzed, no embeddings, or an AI quality score that could not be computed.
-- Show it as is. `warnings` holds the same caveats as a list.
--
-- Each photo's `metrics` may carry `semantic` plus `semantic_axis`
-- ("action" | "expression" | "candid") — a zero-shot score for what the genre
-- is actually judged on, which the technical signals cannot express. Absent
-- when the photo has no embedding (the fast cull ingest skips it) or the preset
-- names no axis.
--
-- @param photoIds table Array of stable photo IDs.
-- @param options table phash_threshold, clip_threshold, time_delta_seconds,
--   culling_preset, use_iqa (defaults true; scores the aesthetic term with
--   CLIP-IQA over stored embeddings), semantic_weight (overrides the preset's
--   weight for the genre axis; 0 disables it), include_stored_metadata
--   (echoes each photo's stored cull_* inputs under photos[].stored_metadata,
--   for building evaluation fixtures) and include_embeddings (echoes each
--   photo's embedding, packed, as photos[].embedding_q8, so a fixture groups
--   the way the backend did when it is replayed).
-- @return table|nil result, string|nil error
---
function SearchIndexAPI.cullPhotos(photoIds, options)
	options = options or {}
	if type(photoIds) ~= "table" or #photoIds == 0 then
		return nil, "photo_ids required"
	end

	local body = {
		photo_ids = photoIds,
		phash_threshold = options.phash_threshold or "auto",
		clip_threshold = options.clip_threshold or "auto",
		culling_preset = options.culling_preset or "default",
	}
	-- "auto" leaves the field out, and the backend then uses the preset's own
	-- burst window (1s default, 2s event, 3s sports). Sending the string would
	-- be a 400. Anything else goes through as before, 2 when unset.
	if options.time_delta_seconds ~= "auto" then
		body.time_delta_seconds = options.time_delta_seconds or 2
	end
	if options.include_stored_metadata then
		body.include_stored_metadata = true
	end
	if options.include_embeddings then
		body.include_embeddings = true
	end
	-- Judge each burst by its key people's faces (named in People, or in many
	-- of the photos). Needs the faces task in the prep pass.
	if options.key_people then
		body.key_people = true
	end
	-- Reorder each burst by the photographer's learned culling style.
	if options.use_taste then
		body.use_taste = true
	end
	-- Choose across the whole selection instead of a pick per burst: a number
	-- of photos or a share of them, and highlights among them.
	if type(options.target_count) == "number" then
		body.target_count = options.target_count
	elseif type(options.target_fraction) == "number" then
		body.target_fraction = options.target_fraction
	end
	if type(options.highlights_count) == "number" and options.highlights_count > 0 then
		body.highlights_count = options.highlights_count
	end
	-- Overrides the preset's own weight for the genre semantic axis (peak
	-- action, expression, candid moment). Exposed so the signal can be swept
	-- from outside without a backend rebuild; nil leaves the preset in charge.
	if type(options.semantic_weight) == "number" then
		body.semantic_weight = options.semantic_weight
	end
	-- How hard to cull: scales the preset's reject margin (see
	-- `Util.cullRejectMarginScale`). nil keeps the preset's own margin.
	if type(options.reject_margin_scale) == "number" then
		body.reject_margin_scale = options.reject_margin_scale
	end

	local result, err = SearchIndexAPI._request("POST", SearchIndexAPI.url("CULL"), body, 300)
	if err then
		log:error("cullPhotos failed: " .. tostring(err))
		return nil, err
	end
	return result
end

---
-- Learns the photographer's culling style from their own decisions.
-- @param labels table Array of { photo_id, flag (-1/0/1), rating (0-5), own (boolean) }.
-- @param preset string|nil Culling preset to rank them with ("auto" when nil).
-- @return table|nil The model summary ({ pairs, groups, agreement, default_agreement, used }),
--         or nil plus the error, which says what to do.
function SearchIndexAPI.learnCullingStyle(labels, preset)
	local result, err = SearchIndexAPI._request(
		"POST",
		SearchIndexAPI.url("CULL_TASTE"),
		{ labels = labels, culling_preset = preset or "auto" },
		1800
	)
	if err then
		log:error("learnCullingStyle failed: " .. tostring(err))
		return nil, err
	end
	return result and result.model or nil, nil
end

---
-- The learned culling style, if any.
-- @return table|nil The model summary or nil when none was learned, plus an error.
function SearchIndexAPI.cullingStyleStatus()
	local result, err = SearchIndexAPI._request("GET", SearchIndexAPI.url("CULL_TASTE"), nil, 30)
	if err then
		return nil, err
	end
	return result and result.model or nil, nil
end

---
-- Forgets the learned culling style.
-- @return boolean|nil Whether one was deleted, plus an error.
function SearchIndexAPI.forgetCullingStyle()
	local result, err = SearchIndexAPI._request("DELETE", SearchIndexAPI.url("CULL_TASTE"), nil, 30)
	if err then
		return nil, err
	end
	return result and result.deleted == true, nil
end
