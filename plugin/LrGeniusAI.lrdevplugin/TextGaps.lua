--[[
Text fields (title, caption, alt text, keywords) and the photos that have some
of them but not all: which ones those are, whether the user wants them filled,
and what a run may write back to Lightroom.

A run that keeps existing data only ever adds text. The backend decides per
photo which fields to generate (`lrg-api/src/text_fields.rs`); this file is the
part only the plugin can do, because only it sees what Lightroom has.
]]

TextGaps = {}

-- The backend's names, in the order they are shown.
TextGaps.FIELDS = { "title", "caption", "alt_text", "keywords" }

local LABELS = { title = "title", caption = "caption", alt_text = "alt text", keywords = "keywords" }

local LIGHTROOM_KEYS = {
	title = "title",
	caption = "caption",
	alt_text = "altTextAccessibility",
	keywords = "keywordTags",
}

-- Photos read from Lightroom per call. Enough that a catalog takes few calls,
-- few enough that the progress bar moves and Cancel is noticed.
local READ_CHUNK = 500

local function isText(value)
	if type(value) == "table" then
		return next(value) ~= nil
	end
	return type(value) == "string" and Util.trim(value) ~= ""
end

--- The fields a run generates, from its options.
--- @param options table generate_title, generate_caption, generate_alt_text, generate_keywords
--- @return table array of field names
function TextGaps.requested(options)
	local fields = {}
	for _, field in ipairs(TextGaps.FIELDS) do
		if options["generate_" .. field] then
			table.insert(fields, field)
		end
	end
	return fields
end

--- The title, caption and alt text a photo has in Lightroom. Sent along by a
--- run that fills gaps, so it generates none of them. Keywords are not among
--- them: generated ones are added to what is there, they replace nothing.
--- @return table array of field names
function TextGaps.inLightroom(photo)
	local fields = {}
	for _, field in ipairs({ "title", "caption", "alt_text" }) do
		if isText(photo:getFormattedMetadata(LIGHTROOM_KEYS[field])) then
			table.insert(fields, field)
		end
	end
	return fields
end

-- What one photo lacks, or nil when a run would not have to fill anything.
local function missingFor(gap, hasNoText, inCatalog, requested, importFirst)
	if hasNoText then
		-- Nothing in the index: an ordinary run generates every field. Not so
		-- once the import has put Lightroom's text there.
		local hasAny = isText(inCatalog.title)
			or isText(inCatalog.caption)
			or isText(inCatalog.altTextAccessibility)
			or isText(inCatalog.keywordTags)
		if not (importFirst and hasAny) then
			return nil
		end
		gap = requested
	end
	local missing = {}
	for _, field in ipairs(gap or {}) do
		local has = isText(inCatalog[LIGHTROOM_KEYS[field]])
		if field == "keywords" and not importFirst then
			has = false
		end
		if not has then
			table.insert(missing, field)
		end
	end
	return #missing > 0 and missing or nil
end

---
-- The photos that have some text but lack one of `fields`.
--
-- A field counts as missing only when it is empty in the index and in
-- Lightroom. One that Lightroom alone has would otherwise bring the photo back
-- on every run, for text the run then must not touch.
--
-- @param photos table LrPhoto list
-- @param photoIds table Their backend IDs, in the same order
-- @param fields table The fields the run generates
-- @param options table|nil { importFirst = boolean (Lightroom's metadata goes
--        into the index before the run), isCanceled = function }
-- @return table|nil array of { photo, fields } in the order of `photos`
-- @return string|nil error ("canceled" when canceled)
-- @return table|nil photo ID -> true for the photos the index has no text for
--
function TextGaps.find(photos, photoIds, fields, options)
	options = options or {}
	if #photos == 0 or #fields == 0 then
		return {}, nil, {}
	end
	local check, err = SearchIndexAPI.checkTextGaps(photoIds, fields)
	if not check then
		return nil, err
	end

	local candidates = {}
	for i, photo in ipairs(photos) do
		local id = photoIds[i]
		if check.gaps[id] or (options.importFirst and check.noText[id]) then
			table.insert(candidates, { photo = photo, id = id })
		end
	end

	local catalog = LrApplication.activeCatalog()
	local keys = {}
	for _, field in ipairs(TextGaps.FIELDS) do
		table.insert(keys, LIGHTROOM_KEYS[field])
	end
	local found = {}
	for first = 1, #candidates, READ_CHUNK do
		if options.isCanceled and options.isCanceled() then
			return nil, "canceled"
		end
		local chunk = {}
		for i = first, math.min(first + READ_CHUNK - 1, #candidates) do
			table.insert(chunk, candidates[i].photo)
		end
		local read = catalog:batchGetFormattedMetadata(chunk, keys)
		for i = first, first + #chunk - 1 do
			local candidate = candidates[i]
			local missing = missingFor(
				check.gaps[candidate.id],
				check.noText[candidate.id],
				read[candidate.photo] or {},
				fields,
				options.importFirst
			)
			if missing then
				table.insert(found, { photo = candidate.photo, fields = missing })
			end
		end
	end
	return found, nil, check.noText
end

--- `photos` plus the photos of `gaps`, in the order of `allPhotos`.
function TextGaps.merge(allPhotos, photos, gaps)
	local wanted = {}
	for _, photo in ipairs(photos) do
		wanted[photo] = true
	end
	for _, gap in ipairs(gaps) do
		wanted[gap.photo] = true
	end
	local merged = {}
	for _, photo in ipairs(allPhotos) do
		if wanted[photo] then
			table.insert(merged, photo)
		end
	end
	return merged
end

--- The question before a run, as title and text.
function TextGaps.describe(gaps)
	local counts = {}
	for _, gap in ipairs(gaps) do
		for _, field in ipairs(gap.fields) do
			counts[field] = (counts[field] or 0) + 1
		end
	end
	local parts = {}
	for _, field in ipairs(TextGaps.FIELDS) do
		if counts[field] then
			table.insert(parts, LABELS[field] .. " (" .. tostring(counts[field]) .. ")")
		end
	end
	local title = #gaps == 1 and "1 photo has only some of the selected text"
		or tostring(#gaps) .. " photos have only some of the selected text"
	local info = "Still empty: "
		.. table.concat(parts, ", ")
		.. ".\n\nFilling them in sends each of these photos to the AI model once, which a cloud provider may charge for. "
		.. "Their existing text is not changed."
	return title, info
end

--- Asks what to do about the photos that have only some text.
--- @return string "fill", "leave" or "cancel"
function TextGaps.ask(gaps)
	local title, info = TextGaps.describe(gaps)
	local answer = LrDialogs.confirm(title, info, "Fill in empty fields", "Cancel", "Leave them as they are")
	if answer == "ok" then
		return "fill"
	elseif answer == "other" then
		return "leave"
	end
	return "cancel"
end

---
-- Which fields of a photo's stored data a run may write to Lightroom.
--
-- The photo data holds everything the index knows, not only what this run
-- generated. A run that keeps existing data writes a field when it generated
-- it, or when Lightroom has nothing there (an earlier run's result that was
-- never saved). Anything else could undo an edit the user made in Lightroom.
--
-- On a photo the index had text for before the run, not even a generated title,
-- caption or alt text replaces one in Lightroom. The run does not generate
-- those for the photo itself, but a virtual copy shares its master's index
-- entry and may have a title of its own.
--
-- @param photo LrPhoto
-- @param response table The photo data (SearchIndexAPI.getPhotoData)
-- @param requested table The fields the run generates
-- @param regenerate boolean The run overwrites existing data
-- @param hadText boolean The index had text for the photo before the run
-- @return table field name -> boolean
-- @return boolean false when there is nothing to write
--
function TextGaps.writable(photo, response, requested, regenerate, hadText)
	local flags = { title = false, caption = false, alt_text = false, keywords = false }
	for _, field in ipairs(requested) do
		flags[field] = true
	end
	-- Absent from a backend that does not record it: write as before.
	if regenerate or type(response.generated_fields) ~= "table" then
		return flags, true
	end
	local generated = {}
	for _, field in ipairs(response.generated_fields) do
		generated[field] = true
	end
	local any = false
	for field, isRequested in pairs(flags) do
		-- Keywords are added to what is there, so they never replace any.
		local mayReplace = generated[field] and (field == "keywords" or not hadText)
		flags[field] = isRequested
			and isText((response.metadata or {})[field])
			and (mayReplace or not isText(photo:getFormattedMetadata(LIGHTROOM_KEYS[field])))
		any = any or flags[field]
	end
	return flags, any
end

--- What "Discard" in the review takes out of the index: the fields this run
--- generated, not text the photo had before.
--- @return table|nil field names for SearchIndexAPI.removePhotoMetadata; nil
---   for everything, as after a run that regenerated it all
function TextGaps.discarded(response, regenerate, withSpecies, withCustomFields)
	if withCustomFields and (regenerate or type(response.generated_fields) ~= "table") then
		-- Named one by one: removing everything would also forget which
		-- keywords of earlier runs are the plug-in's own, and it would never
		-- replace them again.
		response = { generated_fields = { "title", "caption", "alt_text", "keywords" } }
	elseif regenerate or type(response.generated_fields) ~= "table" then
		return nil
	end
	local fields = {}
	for _, field in ipairs(response.generated_fields) do
		table.insert(fields, field)
	end
	if withSpecies then
		table.insert(fields, "species")
	end
	if withCustomFields then
		table.insert(fields, "custom_fields")
	end
	return fields
end

return TextGaps
