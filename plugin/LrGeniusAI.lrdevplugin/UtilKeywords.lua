-- Keywords: reading the AI's keyword trees, people's keywords, and the vocabulary sent along.
-- Part of Util; what every file needs is in Util.lua.

---
-- Splits a flattened keyword list into ordinary keywords and face tags.
--
-- `keywordTagsForExport` flattens person keywords and the rest of the
-- catalog's keywords into one comma-separated list, which is precisely what
-- makes a person's name readable as scenery. Matching is case-insensitive and
-- on the whole name, so a person called "Ivo" pulls "Ivo" out of the keywords
-- and leaves "Ivory Coast" alone.
--
-- Only names that actually occur in `keywords` are reported as face tags: a
-- person keyword excluded from export was never sent to the model before, and
-- this change is about labelling the context correctly, not about widening it.
--
-- @param keywords table Array of keyword strings (may be nil).
-- @param personNames table Array of person names from Util.getPersonKeywordNames (may be nil).
-- @return table Keywords with every person name removed.
-- @return table The person names found among those keywords, in catalog order.
--
function Util.partitionPersonKeywords(keywords, personNames)
	local plain = {}
	local faces = {}

	local personByLower = {}
	if type(personNames) == "table" then
		for _, name in ipairs(personNames) do
			if type(name) == "string" then
				local cleaned = Util.trim(name)
				if cleaned ~= "" then
					personByLower[cleaned:lower()] = cleaned
				end
			end
		end
	end

	local matched = {}
	if type(keywords) == "table" then
		for _, keyword in ipairs(keywords) do
			if type(keyword) == "string" then
				local cleaned = Util.trim(keyword)
				if cleaned ~= "" then
					local person = personByLower[cleaned:lower()]
					if person then
						matched[person] = true
					else
						table.insert(plain, cleaned)
					end
				end
			end
		end
	end

	if type(personNames) == "table" then
		for _, name in ipairs(personNames) do
			if type(name) == "string" then
				local cleaned = Util.trim(name)
				if matched[cleaned] then
					matched[cleaned] = nil
					table.insert(faces, cleaned)
				end
			end
		end
	end

	return plain, faces
end

---
-- Returns true if a table is a keyword leaf object.
-- Supported shape: { name = "keyword", synonyms = { ... } }
local function isKeywordLeafObject(value)
	return type(value) == "table" and type(value.name) == "string"
end

local function cleanStringList(rawList, reservedLowered)
	local cleaned = {}
	local seen = {}
	if reservedLowered then
		for _, lowered in ipairs(reservedLowered) do
			seen[lowered] = true
		end
	end
	if type(rawList) ~= "table" then
		return cleaned
	end
	for _, entry in ipairs(rawList) do
		if type(entry) == "string" then
			local text = Util.trim(entry)
			if text ~= "" then
				local lowered = string.lower(text)
				if not seen[lowered] then
					table.insert(cleaned, text)
					seen[lowered] = true
				end
			end
		end
	end
	return cleaned
end

local function sanitizeKeywordLeaf(value)
	if type(value) == "string" then
		local keyword = Util.trim(value)
		if keyword == "" then
			return nil, {}, {}, {}
		end
		return keyword, {}, {}, {}
	end

	if isKeywordLeafObject(value) then
		local keyword = Util.trim(value.name)
		if keyword == "" then
			return nil, {}, {}, {}
		end

		local nameLower = string.lower(keyword)
		local cleanedSynonyms = cleanStringList(value.synonyms, { nameLower })
		local cleanedAliases = cleanStringList(value.aliases, { nameLower })

		-- synonym_aliases must not collide with the translation names themselves.
		local translationLowers = { nameLower }
		for _, syn in ipairs(cleanedSynonyms) do
			table.insert(translationLowers, string.lower(syn))
		end
		local cleanedSynonymAliases = cleanStringList(value.synonym_aliases, translationLowers)

		return keyword, cleanedSynonyms, cleanedAliases, cleanedSynonymAliases
	end

	return nil, {}, {}, {}
end

local function iterateDeterministic(tbl, callback)
	local stringKeys = {}
	local numberKeys = {}
	for key in pairs(tbl) do
		if type(key) == "number" then
			table.insert(numberKeys, key)
		elseif type(key) == "string" then
			table.insert(stringKeys, key)
		end
	end

	table.sort(stringKeys, function(a, b)
		return a < b
	end)
	table.sort(numberKeys, function(a, b)
		return a < b
	end)

	for _, key in ipairs(stringKeys) do
		callback(key, tbl[key])
	end
	for _, key in ipairs(numberKeys) do
		callback(key, tbl[key])
	end
end

---
-- Extracts all keyword leaf names from the hierarchical table.
-- Keeps an optional metadata map with synonyms for structured leaves.
--
-- @param hierarchicalTable The original table with categories.
-- @return table keywordsVal, table keywordsMeta, table orderedIds
--
function Util.extractAllKeywords(hierarchicalTable)
	if hierarchicalTable == nil or type(hierarchicalTable) ~= "table" then
		return {}, {}, {}
	end

	local result = {}
	local meta = {}
	local orderedIds = {}
	local keywordCounter = 0
	local seenKeywords = {}

	local function recurse(tbl, currentPath)
		iterateDeterministic(tbl, function(key, value)
			local keyIsString = type(key) == "string"

			-- Defensive: ignore string keys that are purely numeric, as they are likely
			-- leaked indices from JSON conversion or previous processing.
			local isNumericKey = keyIsString and (tonumber(key) ~= nil)

			if isKeywordLeafObject(value) or type(value) == "string" then
				-- It's a leaf value (string or leaf object)
				local keywordName, synonyms, aliases, synonymAliases = sanitizeKeywordLeaf(value)
				if keywordName and keywordName ~= "" then
					-- Determine the category path for this keyword
					local finalPath = currentPath
					if keyIsString and not isNumericKey and keywordName ~= key then
						-- If the key is a string and different from the name,
						-- it's likely a parent/category name
						if finalPath == "" then
							finalPath = key
						else
							finalPath = finalPath .. " > " .. key
						end
					end

					-- Deduplication: prevent adding same keyword name under same path
					local dedupeKey = finalPath .. "//" .. keywordName
					if not seenKeywords[dedupeKey] then
						keywordCounter = keywordCounter + 1
						local keywordId = "kw_" .. tostring(keywordCounter)
						result[keywordId] = keywordName
						meta[keywordId] = {
							synonyms = synonyms,
							aliases = aliases,
							synonymAliases = synonymAliases,
							path = finalPath,
						}
						table.insert(orderedIds, keywordId)
						seenKeywords[dedupeKey] = true
					end
				end
			elseif type(value) == "table" then
				-- It's a sub-hierarchy
				local subPath = currentPath
				if keyIsString and not isNumericKey then
					if subPath == "" then
						subPath = key
					else
						subPath = subPath .. " > " .. key
					end
				end
				recurse(value, subPath)
			end
		end)
	end

	recurse(hierarchicalTable, "")

	log:trace("Extracted keywords: " .. Util.dumpTable(result))

	return result, meta, orderedIds
end

---
-- Builds a hierarchical keyword table from a list of full path strings.
-- Each item in pathsWithMeta should be { path = "A > B > C", synonyms = { ... } }
-- @param pathsWithMeta table list of paths and synonyms.
-- @return hierarchical table
--
function Util.buildHierarchyFromPaths(pathsWithMeta)
	local root = {}
	for _, item in ipairs(pathsWithMeta) do
		local parts = Util.split(item.path, ">")
		if #parts > 0 then
			local current = root
			for i = 1, #parts - 1 do
				local catName = Util.trim(parts[i])
				if catName ~= "" then
					if current[catName] == nil then
						current[catName] = {}
					end
					current = current[catName]
				end
			end

			local leafName = Util.trim(parts[#parts])
			if leafName ~= "" then
				local hasSynonyms = item.synonyms and #item.synonyms > 0
				local hasAliases = item.aliases and #item.aliases > 0
				local hasSynonymAliases = item.synonymAliases and #item.synonymAliases > 0
				local leafNode
				if hasSynonyms or hasAliases or hasSynonymAliases then
					leafNode = { name = leafName }
					if hasSynonyms then
						leafNode.synonyms = item.synonyms
					end
					if hasAliases then
						leafNode.aliases = item.aliases
					end
					if hasSynonymAliases then
						leafNode.synonym_aliases = item.synonymAliases
					end
				else
					leafNode = leafName
				end
				table.insert(current, leafNode)
			end
		end
	end
	return root
end

---
-- Flattens a keyword-category structure into a plain list of names.
--
-- Accepts both shapes the plugin sends as `keyword_categories`: the flat array
-- from KeywordConfigProvider, and the nested tree from
-- MetadataManager.getCatalogKeywordHierarchy() (parent name -> child table).
-- Every node name is returned, at every depth, because the backend derives its
-- category labels from that tree and a name at any level can end up as one.
--
-- @param categories table|nil Flat array or nested table of category names.
-- @return table Array of names, in no particular order, with duplicates kept.
--
function Util.flattenKeywordCategoryNames(categories)
	local names = {}
	if type(categories) ~= "table" then
		return names
	end
	local seenTables = {}
	local function recurse(node)
		if seenTables[node] then -- a malformed/cyclic table must not hang the task
			return
		end
		seenTables[node] = true
		for key, value in pairs(node) do
			if type(key) == "string" then
				table.insert(names, key)
			end
			if type(value) == "string" then
				table.insert(names, value)
			elseif type(value) == "table" then
				recurse(value)
			end
		end
	end
	recurse(categories)
	return names
end

---
-- Picks the catalog keyword vocabulary to send to the LLM.
--
-- Selection is by usage: the keywords applied to the most photos are the ones
-- the model should reuse, and a big catalog has far more keywords than fit in a
-- prompt. Category names are pinned — they are the labels the model must sort
-- into, so they survive the cap regardless of how often they are used, and they
-- are merged into this one list instead of being repeated as separate
-- vocabulary entries.
--
-- The selected names come back sorted alphabetically, not by count. This block
-- is run-constant context in the backend prompt, so a stable order keeps the
-- cacheable prefix identical between runs when the selected *set* has not
-- changed — which is the common case, since ordinary tagging shifts counts
-- without changing which keywords are the popular ones.
--
-- @param entries table Array of { name = string, count = number }.
-- @param limit number|nil Maximum names to return (default 500).
-- @param options table|nil { pinned = array of names always included }.
-- @return table Array of keyword names, alphabetically sorted.
--
function Util.rankKeywordsByUsage(entries, limit, options)
	limit = tonumber(limit) or 500
	options = options or {}

	local selected = {} -- lowercased name -> display name
	local selectedCount = 0

	local function claim(name)
		if type(name) ~= "string" then
			return false
		end
		local trimmed = name:gsub("^%s*(.-)%s*$", "%1")
		if trimmed == "" then
			return false
		end
		local key = trimmed:lower()
		if selected[key] then
			return false
		end
		selected[key] = trimmed
		selectedCount = selectedCount + 1
		return true
	end

	-- Pinned names first: they take their slots before the cap applies.
	for _, name in ipairs(options.pinned or {}) do
		if selectedCount >= limit then
			break
		end
		claim(name)
	end

	-- Fold duplicate names (the same word under two parents is one term to the
	-- model) by summing their photo counts.
	local totals, order = {}, {}
	for _, entry in ipairs(entries or {}) do
		if type(entry) == "table" and type(entry.name) == "string" then
			local trimmed = entry.name:gsub("^%s*(.-)%s*$", "%1")
			local key = trimmed:lower()
			if trimmed ~= "" and not selected[key] then
				if not totals[key] then
					totals[key] = { name = trimmed, count = 0 }
					table.insert(order, key)
				end
				totals[key].count = totals[key].count + (tonumber(entry.count) or 0)
			end
		end
	end

	local ranked = {}
	for _, key in ipairs(order) do
		table.insert(ranked, totals[key])
	end
	table.sort(ranked, function(a, b)
		if a.count ~= b.count then
			return a.count > b.count
		end
		return a.name < b.name -- ties resolved by name so the result is deterministic
	end)

	for _, entry in ipairs(ranked) do
		if selectedCount >= limit then
			break
		end
		claim(entry.name)
	end

	local result = {}
	for _, name in pairs(selected) do
		table.insert(result, name)
	end
	table.sort(result)
	return result
end
