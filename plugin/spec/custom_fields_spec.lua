-- Custom fields: what an answer adds to and removes from a photo's keywords,
-- and that everything the user did in Lightroom survives it (issue #530).

require("Defaults")
require("MetadataManager")
require("CustomFields")

local GENRE = {
	id = "g",
	name = "Genre",
	kind = "one_of",
	values = { { name = "Street" }, { name = "Culture" }, { name = "Nobody", keyword = false } },
}
local TEAMS = { id = "t", name = "Team", kind = "many_of", values = { { name = "Red" }, { name = "Blue" } } }

local function plan(field, answer, present, options)
	return CustomFields.plan({ field }, { [field.id] = answer }, function(parent)
		assert.are.equal(CustomFields.parentName(field), parent)
		return present
	end, options or { runId = "r2" })[1]
end

describe("CustomFields.plan", function()
	it("replaces the plug-in's earlier value", function()
		local entry = plan(GENRE, { values = { "Street" }, previous = { "Culture" }, run = "r2" }, { "Culture" })
		assert.are.same({ "Street" }, entry.add)
		assert.are.same({ "Culture" }, entry.remove)
	end)

	it("leaves a value the user corrected, and writes nothing beside it", function()
		local entry = plan(GENRE, { values = { "Street" }, previous = { "Nature" }, run = "r2" }, { "Culture" })
		assert.are.same({}, entry.add)
		assert.are.same({}, entry.remove)
		assert.are.same({ "Culture" }, entry.kept)
	end)

	it("is not held up by a keyword of a generated category with the same name", function()
		local entry = plan(GENRE, { values = { "Street" }, previous = {}, run = "r2" }, { "Close-up" })
		assert.are.same({ "Street" }, entry.add)
		entry = plan(GENRE, { values = { "Street" }, previous = { "Culture" }, run = "r2" }, { "Close-up", "Culture" })
		assert.are.same({ "Street" }, entry.add)
		assert.are.same({ "Culture" }, entry.remove)
	end)

	it("writes an answer an interrupted run left behind, next to generated keywords", function()
		local answer = { values = { "Street" }, previous = { "Street" }, run = "r2" }
		assert.are.same({ "Street" }, plan(GENRE, answer, { "Close-up" }).add)
		answer.run = "r1"
		assert.are.same({ "Street" }, plan(GENRE, answer, { "Close-up" }).add)
	end)

	it("adds to the user's own values when a field may have several", function()
		local entry = plan(TEAMS, { values = { "Red" }, previous = { "Blue" }, run = "r2" }, { "Green", "Blue" })
		assert.are.same({ "Red" }, entry.add)
		assert.are.same({ "Blue" }, entry.remove)
		assert.are.same({ "Green" }, entry.kept)
	end)

	it("takes the old value off when nothing applies any more", function()
		local entry = plan(GENRE, { values = {}, previous = { "Street" }, run = "r2" }, { "Street" })
		assert.are.same({ "Street" }, entry.remove)
		assert.are.same({}, entry.add)
	end)

	it("writes an answer of an earlier run only where Lightroom has none", function()
		local answer = { values = { "Street" }, previous = { "Culture" }, run = "r1" }
		assert.are.same({ "Street" }, plan(GENRE, answer, {}).add)
		local entry = plan(GENRE, answer, { "Culture" })
		assert.are.same({}, entry.add)
		assert.are.same({}, entry.remove)
		assert.are.same({ "Street" }, plan(GENRE, answer, { "Culture" }, { force = true }).add)
	end)

	it("does not write a value the user wants no keyword for", function()
		local entry = plan(GENRE, { values = { "Nobody" }, previous = { "Street" }, run = "r2" }, { "Street" })
		assert.are.same({}, entry.add)
		assert.are.same({ "Street" }, entry.remove)
	end)

	it("changes nothing when the keyword is already there, whatever its case", function()
		local entry = plan(GENRE, { values = { "Street" }, previous = {}, run = "r2" }, { "street" })
		assert.is_false(CustomFields.hasChanges({ entry }))
	end)

	it("keeps fields that share a parent apart", function()
		local view = {
			id = "v",
			name = "View",
			kind = "one_of",
			parent_keyword = "Estate",
			values = { { name = "Interior" }, { name = "Exterior" } },
		}
		local room = {
			id = "r",
			name = "Room",
			kind = "one_of",
			parent_keyword = "Estate",
			values = { { name = "Kitchen" } },
		}
		local result = CustomFields.plan({ view, room }, {
			v = { values = { "Interior" }, previous = { "Exterior" }, run = "r2" },
			r = { values = { "Kitchen" }, previous = {}, run = "r2" },
		}, function()
			return { "Exterior" }
		end, { runId = "r2" })
		assert.are.same({ "Interior" }, result[1].add)
		assert.are.same({ "Exterior" }, result[1].remove)
		assert.are.same({ "Kitchen" }, result[2].add)
		assert.are.same({}, result[2].remove)
	end)
end)

describe("CustomFields.lines", function()
	it("says what a photo gets, what is replaced and what stays", function()
		local entry = plan(GENRE, { values = { "Street" }, previous = { "Culture" }, run = "r2" }, { "Culture" })
		assert.are.same({ "Genre: Street  (replaces Culture)" }, CustomFields.lines({ entry }))
		entry = plan(GENRE, { values = {}, previous = {}, run = "r2" }, {})
		assert.are.same({ "Genre: nothing that fits" }, CustomFields.lines({ entry }))
	end)

	it("leaves out an old answer that is not written again", function()
		local entry = plan(GENRE, { values = { "Street" }, run = "r1" }, { "Street" })
		assert.are.same({}, CustomFields.lines({ entry }))
	end)
end)

describe("CustomFields.withoutFieldKeywords", function()
	it("drops only the fields' own branches", function()
		local keywords = { "Beach", Genre = { "Street" }, Animals = { "Dog" } }
		assert.are.same({ "Beach", Animals = { "Dog" } }, CustomFields.withoutFieldKeywords(keywords, { GENRE }))
	end)
end)

describe("MetadataManager.applyCustomFields", function()
	local saved = {}
	local catalog

	local function newKeyword(name, parent)
		local k = { name = name, parent = parent, children = {}, synonyms = {} }
		k.getName = function()
			return k.name
		end
		k.getParent = function()
			return k.parent
		end
		k.getChildren = function()
			return k.children
		end
		k.getSynonyms = function()
			return k.synonyms
		end
		k.setAttributes = function(_, attributes)
			k.synonyms = attributes.synonyms or k.synonyms
		end
		return k
	end

	local function newPhoto()
		local photo = { keywords = {} }
		photo.getRawMetadata = function()
			return photo.keywords
		end
		photo.addKeyword = function(_, k)
			table.insert(photo.keywords, k)
		end
		photo.removeKeyword = function(_, k)
			for i, present in ipairs(photo.keywords) do
				if present == k then
					table.remove(photo.keywords, i)
					return
				end
			end
		end
		return photo
	end

	local function paths(photo)
		local result = {}
		for _, k in ipairs(photo.keywords) do
			local names = {}
			while k do
				table.insert(names, 1, k.name)
				k = k.parent
			end
			table.insert(result, table.concat(names, " > "))
		end
		table.sort(result)
		return result
	end

	local function options(run)
		return { fields = { GENRE }, runId = run, useTopLevelKeyword = true, topLevelKeyword = "LrGeniusAI" }
	end

	before_each(function()
		saved.activeCatalog = _G.LrApplication.activeCatalog
		saved.top = prefs.knownTopLevelKeywords
		saved.fields = prefs.knownCustomFieldKeywords
		prefs.knownCustomFieldKeywords = nil
		catalog = { roots = {}, writes = 0 }
		catalog.getKeywords = function()
			return catalog.roots
		end
		catalog.createKeyword = function(_, name, _, _, parent)
			local siblings = parent and parent.children or catalog.roots
			for _, existing in ipairs(siblings) do
				if existing.name == name then
					return existing
				end
			end
			local created = newKeyword(name, parent)
			table.insert(siblings, created)
			return created
		end
		catalog.withWriteAccessDo = function(_, _, func)
			catalog.writes = catalog.writes + 1
			func()
			return "executed"
		end
		_G.LrApplication.activeCatalog = function()
			return catalog
		end
	end)

	after_each(function()
		_G.LrApplication.activeCatalog = saved.activeCatalog
		prefs.knownTopLevelKeywords = saved.top
		prefs.knownCustomFieldKeywords = saved.fields
	end)

	it("files the answer under the field and swaps it in the next run", function()
		local photo = newPhoto()
		-- The same word elsewhere in the catalog is neither used nor touched.
		photo:addKeyword(catalog:createKeyword("Street", {}, true, nil, true))

		local warnings =
			MetadataManager.applyCustomFields(photo, { g = { values = { "Street" }, run = "r1" } }, options("r1"))
		assert.are.same({}, warnings)
		assert.are.same({ "LrGeniusAI > Genre > Street", "Street" }, paths(photo))

		MetadataManager.applyCustomFields(
			photo,
			{ g = { values = { "Culture" }, previous = { "Street" }, run = "r2" } },
			options("r2")
		)
		assert.are.same({ "LrGeniusAI > Genre > Culture", "Street" }, paths(photo))
	end)

	it("opens no write gate when there is nothing to change", function()
		MetadataManager.applyCustomFields(newPhoto(), { g = { values = {}, run = "r1" } }, options("r1"))
		MetadataManager.applyCustomFields(newPhoto(), nil, options("r1"))
		assert.are.equal(0, catalog.writes)
	end)

	it("says so when the catalog stayed busy", function()
		catalog.withWriteAccessDo = function()
			return "aborted"
		end
		local warnings =
			MetadataManager.applyCustomFields(newPhoto(), { g = { values = { "Street" }, run = "r1" } }, options("r1"))
		assert.are.equal(1, #warnings)
		assert.is_truthy(warnings[1]:find("custom fields were not saved", 1, true))
	end)

	it("keeps the field's keywords out of de-clutter, vocabulary and categories", function()
		local photo = newPhoto()
		MetadataManager.applyCustomFields(photo, { g = { values = { "Street" }, run = "r1" } }, options("r1"))
		local animals = catalog:createKeyword("Animals", {}, false, catalog.roots[1], true)
		catalog:createKeyword("Dog", {}, true, animals, true)

		local index = MetadataManager.buildAliasIndex(catalog, catalog.roots[1])
		assert.is_nil(index.byName["street"])
		assert.is_truthy(index.byName["dog"])
		index = MetadataManager.buildAliasIndex(catalog, nil)
		assert.is_nil(index.byName["street"])
		assert.is_truthy(index.byName["dog"])
		assert.are.same({ Animals = {} }, MetadataManager.getCatalogKeywordHierarchy())
	end)
end)
