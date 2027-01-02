-- Culling: presets, the summary of a run, and the flags, ratings and labels it writes.
-- Part of Util; what every file needs is in Util.lua.

---
-- Whether a culling preset judges the moment: emotion, expression, action.
--
-- Mirrors the backend presets, where every one but `default` gives the moment
-- weight. `default` spans every genre and has no moment question that is right
-- for all of them. The moment is read from the SigLIP2 embedding, which is
-- why this decides what the cull prep pass computes. `auto` counts too: it
-- chooses each burst's preset from the genre, which is read from the same
-- embedding.
--
-- @param preset string|nil Culling preset name.
-- @return boolean
--
function Util.cullPresetJudgesMoment(preset)
	return type(preset) == "string" and preset ~= "" and preset ~= "default"
end

local CULL_PRESET_NAMES = {
	auto = "Auto by genre",
	default = "Default",
	event = "Event",
	portrait = "Portrait",
	sports = "Sports",
	street = "Street",
	wildlife = "Wildlife",
}

---
-- The preset line of the cull's completion message.
--
-- Under `auto` the backend says how many groups each preset ranked
-- (`summary.presets`), which is what the genre chose: most groups first.
-- Otherwise the one preset of the run.
--
-- @param summary table|nil The `/v1/cull/grade` summary.
-- @param requested string|nil The preset the dialog asked for.
-- @return string
--
function Util.cullPresetSummary(summary, requested)
	summary = type(summary) == "table" and summary or {}
	local chosen = {}
	if type(summary.presets) == "table" then
		for name, count in pairs(summary.presets) do
			if type(count) == "number" and count > 0 then
				chosen[#chosen + 1] = { name = name, count = count }
			end
		end
	end
	if #chosen == 0 then
		local name = summary.culling_preset or requested or "default"
		return CULL_PRESET_NAMES[name] or tostring(name)
	end
	table.sort(chosen, function(a, b)
		if a.count ~= b.count then
			return a.count > b.count
		end
		return a.name < b.name
	end)
	local parts = {}
	for _, entry in ipairs(chosen) do
		parts[#parts + 1] = string.format(
			"%s %d %s",
			CULL_PRESET_NAMES[entry.name] or entry.name,
			entry.count,
			entry.count == 1 and "group" or "groups"
		)
	end
	return "Auto by genre (" .. table.concat(parts, ", ") .. ")"
end

---
-- The index tasks the cull prep pass sends for a preset.
--
-- `cull` alone is the fast path: pHash, image metrics, face quality, no
-- embedding. A preset that judges the moment adds `embeddings`, because
-- without one the backend has nothing to judge it from and quietly ranks on
-- sharpness alone — the very gap the moment exists to close.
--
-- Key people add `faces`: telling people apart needs face recognition, which
-- the fast pass leaves out.
--
-- @param preset string|nil Culling preset name.
-- @param keyPeople boolean|nil Whether the cull judges by key people.
-- @return table Task names.
--
function Util.cullPrepTasks(preset, keyPeople)
	local tasks = { "cull" }
	if Util.cullPresetJudgesMoment(preset) then
		table.insert(tasks, "embeddings")
	end
	if keyPeople then
		table.insert(tasks, "faces")
	end
	return tasks
end

---
-- The request fields for what the cull keeps: nothing for "the pick of every
-- burst", `target_count` for a number of photos, `target_fraction` for a
-- share (in percent in the dialog), and `highlights_count` when above 0.
--
-- @param mode string|nil "burst", "count" or "percent".
-- @param amount number|nil The number, or the percentage.
-- @param highlights number|nil How many highlights.
-- @return table
--
function Util.cullTargetFields(mode, amount, highlights)
	local fields = {}
	amount = tonumber(amount)
	if mode == "count" and amount and amount >= 1 then
		fields.target_count = math.floor(amount + 0.5)
	elseif mode == "percent" and amount and amount > 0 then
		fields.target_fraction = math.min(amount, 100) / 100
	end
	highlights = tonumber(highlights)
	if highlights and highlights >= 1 then
		fields.highlights_count = math.floor(highlights + 0.5)
	end
	return fields
end

---
-- The line of the cull's completion message about a target, or nil when the
-- cull kept the pick of every burst.
--
-- @param summary table|nil The `/v1/cull/grade` summary.
-- @return string|nil
--
function Util.cullSelectionLine(summary)
	local selection = type(summary) == "table" and summary.selection or nil
	if type(selection) ~= "table" then
		return nil
	end
	local chosen = tonumber(selection.selected_count) or 0
	local scenes = tonumber(selection.scene_count) or 0
	local highlights = type(selection.highlight_photo_ids) == "table" and #selection.highlight_photo_ids or 0
	local line = string.format(
		"Kept %d %s across %d %s; they are the picks.",
		chosen,
		chosen == 1 and "photo" or "photos",
		scenes,
		scenes == 1 and "scene" or "scenes"
	)
	if highlights > 0 then
		line = line
			.. string.format(" %d %s in the Highlights collection.", highlights, highlights == 1 and "is" or "are")
	end
	return line
end

---
-- The line of the cull's completion message about key people, or nil when
-- they were not asked for.
--
-- @param summary table|nil The `/v1/cull/grade` summary.
-- @return string|nil
--
function Util.cullKeyPeopleLine(summary)
	local key = type(summary) == "table" and summary.key_people or nil
	if type(key) ~= "table" then
		return nil
	end
	local named = type(key.named) == "table" and key.named or {}
	local unnamed = tonumber(key.unnamed) or 0
	local groups = tonumber(key.groups) or 0
	if #named == 0 and unnamed == 0 then
		return nil
	end
	local who = {}
	for _, name in ipairs(named) do
		table.insert(who, name)
	end
	if unnamed > 0 then
		table.insert(who, string.format("%d %s not named in People", unnamed, unnamed == 1 and "person" or "people"))
	end
	local list
	if #who == 1 then
		list = who[1]
	else
		list = table.concat(who, ", ", 1, #who - 1) .. " and " .. who[#who]
	end
	return string.format(
		"Key people: %s. %d %s judged by their faces.",
		list,
		groups,
		groups == 1 and "group was" or "groups were"
	)
end

---
-- How hard to cull, as the factor the backend applies to the preset's reject
-- margin (`reject_margin_scale` on `/cull/grade`). The preset decides what a
-- good frame looks like; how many near-misses to keep is the photographer's
-- call and changes from job to job, so it is a dialog setting, not a preset.
--
-- Above 1 widens the margin (fewer reject candidates), below 1 narrows it.
-- The defect rules — blur, blink, occlusion — are not scaled: a blink is a
-- blink however gentle the cull.
Util.CULL_STRENGTH_SCALE = { gentle = 1.5, balanced = 1.0, strict = 0.6 }

---
-- @param strength string|nil "gentle", "balanced" or "strict".
-- @return number The margin scale; 1.0 for anything unknown.
--
function Util.cullRejectMarginScale(strength)
	return Util.CULL_STRENGTH_SCALE[strength] or 1.0
end

---
-- Star ratings written for a cull decision when the user asks for them.
-- Picks and alternates only: a reject candidate gets the reject flag, and a
-- star on a frame about to be deleted would only confuse the filter bar.
Util.CULL_RATING_BY_DECISION = { pick = 3, alternate = 2 }

---
-- Lightroom's colour label for a reject candidate that carried its group's
-- strongest moment ("look before deleting"). Purple is the label photographers
-- use least, so it is the one least likely to collide with their own system.
Util.CULL_STRONG_MOMENT_LABEL = "purple"

---
-- The culling decision the plugin stores for one ranked photo.
--
-- @param photoResult table One entry of `groups[].photos` from `/cull/grade`.
-- @return string "pick", "reject_candidate" or "alternate".
--
function Util.cullDecisionOf(photoResult)
	if type(photoResult) ~= "table" then
		return "alternate"
	end
	-- Under a target the picks are the photos chosen across the selection,
	-- including the only frame of a scene that is a reject candidate.
	if photoResult.selected ~= nil then
		if photoResult.selected then
			return "pick"
		elseif photoResult.reject_candidate then
			return "reject_candidate"
		end
		return "alternate"
	end
	if photoResult.winner then
		return "pick"
	elseif photoResult.reject_candidate then
		return "reject_candidate"
	end
	return "alternate"
end

---
-- The `cull_score` of every ranked photo, by photo ID.
--
-- @param groups table `groups` from `/cull/grade`.
-- @return table photoId -> number.
--
function Util.cullScoresById(groups)
	local scores = {}
	for _, group in ipairs(groups or {}) do
		for _, photoResult in ipairs(group.photos or {}) do
			local id = photoResult.photo_id
			if id then
				scores[id] = tonumber(photoResult.cull_score) or 0
			end
		end
	end
	return scores
end

---
-- Orders photo IDs by culling score so a result collection reads as a review
-- queue: picks best first, reject candidates worst first. Lightroom shows a
-- collection in the order its photos were added when its sort is Custom
-- Order, which is what makes this worth doing. Ties keep their input order.
--
-- @param ids table Array of photo IDs.
-- @param scores table photoId -> number, from `Util.cullScoresById`.
-- @param worstFirst boolean|nil Ascending by score when true.
-- @return table A new array.
--
function Util.cullSortByScore(ids, scores, worstFirst)
	local entries = {}
	for index, id in ipairs(ids or {}) do
		table.insert(entries, { id = id, score = (scores or {})[id] or 0, index = index })
	end
	table.sort(entries, function(a, b)
		if a.score ~= b.score then
			if worstFirst then
				return a.score < b.score
			end
			return a.score > b.score
		end
		return a.index < b.index
	end)
	local sorted = {}
	for _, entry in ipairs(entries) do
		table.insert(sorted, entry.id)
	end
	return sorted
end

---
-- Encodes what a cull wrote on a photo, for the `cullWritten` plugin field:
-- `flag=1 rating=3 label=purple`, fields the cull does not own left out.
-- Empty string when it owns nothing, so the field can be cleared.
--
-- @param written table { pickStatus = n?, rating = n?, colorNameForLabel = s? }
-- @return string
--
function Util.cullWrittenEncode(written)
	written = written or {}
	local parts = {}
	if type(written.pickStatus) == "number" and written.pickStatus ~= 0 then
		table.insert(parts, "flag=" .. tostring(written.pickStatus))
	end
	if type(written.rating) == "number" and written.rating > 0 then
		table.insert(parts, "rating=" .. tostring(written.rating))
	end
	if type(written.colorNameForLabel) == "string" and written.colorNameForLabel ~= "" then
		table.insert(parts, "label=" .. written.colorNameForLabel)
	end
	return table.concat(parts, " ")
end

---
-- Inverse of `Util.cullWrittenEncode`; anything unreadable decodes as nothing.
--
-- @param text string|nil
-- @return table { pickStatus = n?, rating = n?, colorNameForLabel = s? }
--
function Util.cullWrittenDecode(text)
	local written = {}
	if type(text) ~= "string" then
		return written
	end
	for key, value in text:gmatch("(%a+)=(%S+)") do
		if key == "flag" then
			written.pickStatus = tonumber(value)
		elseif key == "rating" then
			written.rating = tonumber(value)
		elseif key == "label" then
			written.colorNameForLabel = value
		end
	end
	return written
end

---
-- The decisions a culling style is learned from: each photo's flag and stars,
-- and whether they are the photographer's own (`own`) — anything that differs
-- from what the last cull wrote, including a cull's flag the photographer
-- took away. A cull's mark left as it was is not theirs.
--
-- @param current table photoId -> { pickStatus, rating, written }, as
--        `Util.cullCurrentMarks` returns it.
-- @return table Array of { photo_id, flag, rating, own }, by photo ID.
--
function Util.cullTasteLabels(current)
	local labels = {}
	for photoId, marks in pairs(current or {}) do
		local flag = tonumber(marks.pickStatus) or 0
		local rating = tonumber(marks.rating) or 0
		local wrote = type(marks.written) == "table" and marks.written or {}
		local own = flag ~= (tonumber(wrote.pickStatus) or 0) or rating ~= (tonumber(wrote.rating) or 0)
		table.insert(labels, { photo_id = photoId, flag = flag, rating = rating, own = own })
	end
	table.sort(labels, function(a, b)
		return a.photo_id < b.photo_id
	end)
	return labels
end

---
-- What a learned culling style is, in words: how many decisions it came from,
-- how often it agrees with the photographer against the default ranking, and
-- whether culling will use it.
--
-- @param model table|nil `{ pairs, groups, agreement, default_agreement, used }`.
-- @return string
--
function Util.cullingStyleSummary(model)
	if type(model) ~= "table" then
		return "No culling style has been learned yet."
	end
	local line = string.format(
		"Learned from %d decisions in %d bursts. It agrees with your own choices %d%% of the time; "
			.. "the default ranking %d%%.",
		tonumber(model.pairs) or 0,
		tonumber(model.groups) or 0,
		math.floor((tonumber(model.agreement) or 0) * 100 + 0.5),
		math.floor((tonumber(model.default_agreement) or 0) * 100 + 0.5)
	)
	if model.used then
		return line .. " Cull Similar Photos uses it when 'Use my culling style' is ticked."
	end
	return line
		.. " It does not agree with you more often than the default ranking, so culling will not use it. "
		.. "Learning from more shoots you culled yourself may change that."
end

---
-- What the catalog holds now for the photos a cull touched — flag, stars and
-- colour label — plus what the last cull wrote (`cullWritten`), by photo ID.
-- `Util.cullFlagPlan` compares the two to tell the cull's own marks from the
-- photographer's.
--
-- One batched read; falls back to per-photo reads if the batch call fails, as
-- `PhotoSelector` does, so a read error degrades to slower rather than to
-- "no flags applied".
-- Shared by the cull and 'Learn My Culling Style', which needs the same
-- tell between the cull's marks and the photographer's.
-- @return table photoId -> { pickStatus, rating, colorNameForLabel, written }
function Util.cullCurrentMarks(catalog, photoById)
	local photos = {}
	local idByPhoto = {}
	for photoId, photo in pairs(photoById) do
		table.insert(photos, photo)
		idByPhoto[photo] = photoId
	end
	local keys = { "pickStatus", "rating", "colorNameForLabel" }
	local current = {}
	local ok, batch = LrTasks.pcall(function()
		return catalog:batchGetRawMetadata(photos, keys)
	end)
	if ok and type(batch) == "table" then
		for photo, values in pairs(batch) do
			local photoId = idByPhoto[photo]
			if photoId and type(values) == "table" then
				current[photoId] = values
			end
		end
	else
		log:warn("batchGetRawMetadata failed before applying cull flags; reading per photo: " .. tostring(batch))
		for photoId, photo in pairs(photoById) do
			current[photoId] = {
				pickStatus = photo:getRawMetadata("pickStatus"),
				rating = photo:getRawMetadata("rating"),
				colorNameForLabel = photo:getRawMetadata("colorNameForLabel"),
			}
		end
	end
	-- What the last cull wrote. Read per photo with `noThrow`: a catalog that
	-- never saw this field (older plugin) simply has nothing recorded, which
	-- makes every existing mark the photographer's — the safe reading.
	for photoId, photo in pairs(photoById) do
		local okProp, written = LrTasks.pcall(function()
			return photo:getPropertyForPlugin(_PLUGIN, "cullWritten", nil, true)
		end)
		current[photoId] = current[photoId] or {}
		current[photoId].written = Util.cullWrittenDecode(okProp and written or nil)
	end
	return current
end

---
-- Decides which Lightroom flags, star ratings and colour labels a cull result
-- should write, photo by photo, and what it must leave alone.
--
-- Pure: it reads the backend result, what the catalog holds now, and what an
-- earlier cull wrote (`cullWritten`), and returns the writes for the task to
-- apply inside one undoable write-access block. Frames of a bracket, focus
-- stack or panorama (`keep_all`) are never touched — every one of them is
-- wanted.
--
-- Ownership is what makes a re-run safe. A mark equal to what the last cull
-- wrote is the cull's: it is refreshed to this run's decision, or cleared
-- when the decision no longer calls for it (an earlier pick that is now an
-- alternate loses its flag, an earlier "look before deleting" label goes).
-- Any other mark is the photographer's and is left alone and counted —
-- unless `overwriteUserMarks` is on, which is the explicit "re-cull from
-- scratch" and the only way a user flag is ever changed.
--
-- @param groups table `groups` from `/cull/grade`.
-- @param options table `flagPicks`, `flagRejects`, `rateByDecision`,
--        `labelStrongMoment`, `overwriteUserMarks` (booleans).
-- @param current table photoId -> { pickStatus = n, rating = n,
--        colorNameForLabel = s, written = table }; what the catalog holds now
--        and what the last cull wrote, decoded.
-- @return table plan: photoId -> { pickStatus = n?, rating = n|false?,
--         colorNameForLabel = s|false?, written = string }; `false` clears a
--         value, `written` is the new `cullWritten` field.
-- @return table counts: `picks`, `rejects`, `cleared`, `ratings`,
--         `ratingsCleared`, `labels`, `labelsCleared`, `keptFlags`,
--         `keptRatings`, `keptLabels` (the last three are the photographer's
--         own marks that were left alone).
--
function Util.cullFlagPlan(groups, options, current)
	options = options or {}
	current = current or {}
	local plan = {}
	local counts = {
		picks = 0,
		rejects = 0,
		cleared = 0,
		ratings = 0,
		ratingsCleared = 0,
		labels = 0,
		labelsCleared = 0,
		keptFlags = 0,
		keptRatings = 0,
		keptLabels = 0,
	}
	local overwrite = options.overwriteUserMarks == true
	local flagsOn = options.flagPicks or options.flagRejects

	local function isLabel(value)
		return type(value) == "string" and value ~= "" and value ~= "none" and value ~= "gray" and value ~= "grey"
	end

	for _, group in ipairs(groups or {}) do
		if group.keep_all ~= true then
			for _, photoResult in ipairs(group.photos or {}) do
				local id = photoResult.photo_id
				if id then
					local decision = Util.cullDecisionOf(photoResult)
					local now = current[id] or {}
					local wrote = now.written or {}
					local nowFlag = tonumber(now.pickStatus) or 0
					local nowRating = tonumber(now.rating) or 0
					local nowLabel = isLabel(now.colorNameForLabel) and now.colorNameForLabel or nil
					-- A mark is the cull's when it still reads what the cull wrote.
					local flagIsOurs = nowFlag ~= 0 and wrote.pickStatus == nowFlag
					local ratingIsOurs = nowRating > 0 and wrote.rating == nowRating
					local labelIsOurs = nowLabel ~= nil and wrote.colorNameForLabel == nowLabel
					local change = {}
					local written = {}

					-- Flags. `wantFlag` 0 means "no flag of ours here".
					local wantFlag = 0
					if decision == "pick" and options.flagPicks then
						wantFlag = 1
					elseif decision == "reject_candidate" and options.flagRejects then
						wantFlag = -1
					end
					if flagsOn then
						if wantFlag ~= 0 then
							if nowFlag == wantFlag then
								written.pickStatus = wantFlag
							elseif nowFlag == 0 or flagIsOurs or overwrite then
								change.pickStatus = wantFlag
								written.pickStatus = wantFlag
								if wantFlag == 1 then
									counts.picks = counts.picks + 1
								else
									counts.rejects = counts.rejects + 1
								end
							else
								counts.keptFlags = counts.keptFlags + 1
							end
						elseif nowFlag ~= 0 and (flagIsOurs or overwrite) then
							change.pickStatus = 0
							counts.cleared = counts.cleared + 1
						end
					elseif flagIsOurs then
						-- Flags switched off this run: an earlier cull's flag stays
						-- but is no longer tracked as ours.
						written.pickStatus = nil
					end

					-- Stars.
					local wantRating = options.rateByDecision and Util.CULL_RATING_BY_DECISION[decision] or nil
					if wantRating then
						if nowRating == wantRating then
							written.rating = wantRating
						elseif nowRating == 0 or ratingIsOurs or overwrite then
							change.rating = wantRating
							written.rating = wantRating
							counts.ratings = counts.ratings + 1
						else
							counts.keptRatings = counts.keptRatings + 1
						end
					elseif options.rateByDecision and ratingIsOurs then
						change.rating = false
						counts.ratingsCleared = counts.ratingsCleared + 1
					end

					-- "Look before deleting" label.
					local wantLabel = options.labelStrongMoment
						and decision == "reject_candidate"
						and Util.table_contains(photoResult.reason_codes or {}, "strong_moment_but_unusable")
					if wantLabel then
						if nowLabel == Util.CULL_STRONG_MOMENT_LABEL then
							written.colorNameForLabel = nowLabel
						elseif nowLabel == nil or labelIsOurs or overwrite then
							change.colorNameForLabel = Util.CULL_STRONG_MOMENT_LABEL
							written.colorNameForLabel = Util.CULL_STRONG_MOMENT_LABEL
							counts.labels = counts.labels + 1
						else
							counts.keptLabels = counts.keptLabels + 1
						end
					elseif options.labelStrongMoment and labelIsOurs then
						change.colorNameForLabel = false
						counts.labelsCleared = counts.labelsCleared + 1
					end

					-- Record ownership whenever it changed, including to nothing.
					local encoded = Util.cullWrittenEncode(written)
					local before = Util.cullWrittenEncode(wrote)
					if encoded ~= before then
						change.written = encoded
					end
					if next(change) ~= nil then
						plan[id] = change
					end
				end
			end
		end
	end
	return plan, counts
end

---
-- The lines the completion dialog adds for what `Util.cullFlagPlan` wrote and
-- what it left alone. Empty when nothing was asked for.
--
-- @param counts table Second return of `Util.cullFlagPlan`.
-- @return table Array of strings.
--
function Util.cullFlagSummaryLines(counts)
	counts = counts or {}
	local lines = {}
	local wrote = {}
	if (counts.picks or 0) > 0 then
		table.insert(wrote, tostring(counts.picks) .. " flagged as picks")
	end
	if (counts.rejects or 0) > 0 then
		table.insert(wrote, tostring(counts.rejects) .. " flagged as rejected")
	end
	if (counts.cleared or 0) > 0 then
		table.insert(wrote, tostring(counts.cleared) .. " unflagged")
	end
	if (counts.ratings or 0) > 0 then
		table.insert(wrote, tostring(counts.ratings) .. " star ratings set")
	end
	if (counts.labels or 0) > 0 then
		table.insert(wrote, tostring(counts.labels) .. " purple 'look before deleting' labels")
	end
	if (counts.ratingsCleared or 0) > 0 then
		table.insert(wrote, tostring(counts.ratingsCleared) .. " earlier star ratings removed")
	end
	if (counts.labelsCleared or 0) > 0 then
		table.insert(wrote, tostring(counts.labelsCleared) .. " earlier labels removed")
	end
	if #wrote > 0 then
		table.insert(lines, "Lightroom: " .. table.concat(wrote, ", ") .. ". Undo with Cmd/Ctrl+Z.")
	end
	local kept = {}
	if (counts.keptFlags or 0) > 0 then
		table.insert(kept, tostring(counts.keptFlags) .. " flags")
	end
	if (counts.keptRatings or 0) > 0 then
		table.insert(kept, tostring(counts.keptRatings) .. " ratings")
	end
	if (counts.keptLabels or 0) > 0 then
		table.insert(kept, tostring(counts.keptLabels) .. " labels")
	end
	if #kept > 0 then
		table.insert(lines, "Left alone because you set them yourself: " .. table.concat(kept, ", ") .. ".")
	end
	return lines
end
