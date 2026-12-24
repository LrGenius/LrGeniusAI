-- CustomFields.lua
-- The pure half of custom fields: the user's own questions about a photo, each
-- with the answers the user allows (issue #530). The backend keeps the
-- definitions in sets, edited on a browser page, and the answers with each
-- photo. This module works out which keywords an answer adds and removes;
-- MetadataManager.applyCustomFields writes them. Tested headless in
-- plugin/spec/custom_fields_spec.lua.

CustomFields = {}

local function key(name)
	return string.lower(Util.trim(tostring(name or "")))
end

local function setOf(names)
	local set = {}
	for _, name in ipairs(names or {}) do
		set[key(name)] = true
	end
	return set
end

---
-- The keyword a field's values are filed under.
function CustomFields.parentName(field)
	local parent = Util.trim(field.parent_keyword or "")
	return parent ~= "" and parent or Util.trim(field.name or "")
end

---
-- Entries for the set picker, "None" first.
-- @param sets table|nil The backend's list of sets
-- @return table popup_menu items; a value is the set's id, "" for none
function CustomFields.menuItems(sets)
	local items = { { title = "None", value = "" } }
	for _, set in ipairs(sets or {}) do
		table.insert(items, { title = set.name, value = set.id })
	end
	return items
end

--- The set with this id, or nil.
function CustomFields.findSet(sets, id)
	for _, set in ipairs(sets or {}) do
		if set.id == id then
			return set
		end
	end
	return nil
end

--- The fields of every set, for writing answers of any run.
function CustomFields.allFields(sets)
	local fields = {}
	for _, set in ipairs(sets or {}) do
		for _, field in ipairs(set.fields or {}) do
			table.insert(fields, field)
		end
	end
	return fields
end

--- Values the user does not want as keywords, such as "no".
local function withoutKeyword(field)
	local names = {}
	for _, value in ipairs(field.values or {}) do
		if value.keyword == false then
			names[key(value.name)] = true
		end
	end
	return names
end

---
-- What the answers of a photo mean for its keywords.
--
-- A field owns the keywords it wrote, which are its answer now and the one
-- before (`previous`). Those are replaced. Any other keyword under the field's
-- parent stays. A field with one value then writes nothing if the user has
-- corrected it: the photo has another of the field's values, or something else
-- in place of the earlier answer. A keyword that merely shares the parent, such
-- as one of a generated category of the same name, does not count.
--
-- An answer that is not from this run is written only when the photo has no
-- keyword of the field yet: the index has it, but writing it again would undo
-- what the user has done to it in Lightroom since.
--
-- @param fields table Field definitions
-- @param answers table|nil `custom_fields` of the photo data, by field id
-- @param keywordsUnder function parent name -> names of the photo's keywords
--   directly under it
-- @param options table `runId`: this run; `force`: treat every answer as new
-- @return table One entry per field that has an answer: `field`, `parent`,
--   `values`, `previous`, `fresh`, `add`, `remove`, `kept` (the user's own)
function CustomFields.plan(fields, answers, keywordsUnder, options)
	options = options or {}
	answers = type(answers) == "table" and answers or {}
	local plan = {}
	for _, field in ipairs(fields or {}) do
		local answer = answers[field.id]
		if type(answer) == "table" then
			local parent = CustomFields.parentName(field)
			local entry = {
				field = field,
				parent = parent,
				values = answer.values or {},
				previous = answer.previous or {},
				fresh = options.force or (options.runId ~= nil and answer.run == options.runId),
				add = {},
				remove = {},
				kept = {},
			}

			-- Fields may share a parent. What another one can write is neither
			-- the user's correction of this field nor this field's to remove.
			local others, othersCurrent = {}, {}
			for _, other in ipairs(fields) do
				if other ~= field and key(CustomFields.parentName(other)) == key(parent) then
					for _, value in ipairs(other.values or {}) do
						others[key(value.name)] = true
					end
					local otherAnswer = answers[other.id] or {}
					for name in pairs(setOf(otherAnswer.previous)) do
						others[name] = true
					end
					for name in pairs(setOf(otherAnswer.values)) do
						others[name] = true
						othersCurrent[name] = true
					end
				end
			end

			local own = setOf(entry.values)
			for name in pairs(setOf(entry.previous)) do
				own[name] = true
			end
			local noKeyword = withoutKeyword(field)
			local wanted = {}
			for _, value in ipairs(entry.values) do
				if not noKeyword[key(value)] then
					wanted[key(value)] = true
				end
			end

			local present, ownPresent = {}, false
			for _, name in ipairs(keywordsUnder(parent) or {}) do
				local k = key(name)
				present[k] = true
				if own[k] then
					ownPresent = true
					if not wanted[k] and not othersCurrent[k] then
						table.insert(entry.remove, name)
					end
				elseif not others[k] then
					table.insert(entry.kept, name)
				end
			end

			local corrected = false
			if field.kind == "one_of" and #entry.kept > 0 then
				local allowed = {}
				for _, value in ipairs(field.values or {}) do
					allowed[key(value.name)] = true
				end
				for _, name in ipairs(entry.kept) do
					corrected = corrected or allowed[key(name)] == true
				end
				local written, stillThere = false, false
				for name in pairs(setOf(entry.previous)) do
					written = written or not noKeyword[name]
					stillThere = stillThere or present[name] == true
				end
				corrected = corrected or (written and not stillThere)
			end
			local touched = ownPresent or #entry.kept > 0
			if not entry.fresh and touched then
				entry.remove = {}
			elseif not corrected then
				for _, value in ipairs(entry.values) do
					if wanted[key(value)] and not present[key(value)] then
						table.insert(entry.add, value)
					end
				end
			end
			table.insert(plan, entry)
		end
	end
	return plan
end

--- Whether a plan writes anything.
function CustomFields.hasChanges(plan)
	for _, entry in ipairs(plan or {}) do
		if #entry.add > 0 or #entry.remove > 0 then
			return true
		end
	end
	return false
end

---
-- The answers of a plan in words, for the review dialog. Only what this run
-- answered or is about to write.
-- @return table List of lines
function CustomFields.lines(plan)
	local lines = {}
	for _, entry in ipairs(plan or {}) do
		if entry.fresh or #entry.add > 0 then
			local line = entry.field.name .. ": "
			line = line .. (#entry.values > 0 and table.concat(entry.values, ", ") or "nothing that fits")
			if #entry.remove > 0 then
				line = line .. "  (replaces " .. table.concat(entry.remove, ", ") .. ")"
			end
			if #entry.kept > 0 then
				line = line .. "  (your own keyword stays: " .. table.concat(entry.kept, ", ") .. ")"
			end
			table.insert(lines, line)
		end
	end
	return lines
end

---
-- A photo's stored keywords without those of the fields.
--
-- The index also learns the field keywords, as part of the photo's keywords in
-- the catalog. "Retrieve Metadata" writes them from the answers; from the
-- keyword list they would come back beside a newer answer.
-- @param keywords table|nil The keyword hierarchy of the photo data
-- @param fields table Field definitions
-- @return table|nil
function CustomFields.withoutFieldKeywords(keywords, fields)
	if type(keywords) ~= "table" then
		return keywords
	end
	local parents = {}
	for _, field in ipairs(fields or {}) do
		parents[key(CustomFields.parentName(field))] = true
	end
	local kept = {}
	for name, value in pairs(keywords) do
		if not (type(name) == "string" and type(value) == "table" and parents[key(name)]) then
			kept[name] = value
		end
	end
	return kept
end

return CustomFields
