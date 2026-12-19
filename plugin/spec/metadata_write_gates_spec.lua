-- A write gate Lightroom gives up on (the catalog stayed busy past the
-- timeout) returns "aborted" instead of throwing. MetadataManager ignored that
-- return value, so a photo whose text, keywords, species fields or aesthetic
-- score were never written counted as written, and nothing told the user.

require("Defaults")
require("MetadataManager")

-- A catalog whose every gate is aborted. It records the gates it was asked
-- for, so a spec can tell which writes were attempted and with what timeout.
local function busyCatalog()
	local gates = {}
	return {
		gates = gates,
		withWriteAccessDo = function(_, name, _, options)
			table.insert(gates, { kind = "write", name = name, timeout = options and options.timeout })
			return "aborted"
		end,
		withPrivateWriteAccessDo = function(_, _, options)
			table.insert(gates, { kind = "private", timeout = options and options.timeout })
			return "aborted"
		end,
	}
end

local photo = {
	getFormattedMetadata = function()
		return ""
	end,
}

local function containing(list, text)
	for _, item in ipairs(list) do
		if tostring(item):find(text, 1, true) then
			return true
		end
	end
	return false
end

describe("MetadataManager write gates that Lightroom aborts", function()
	local saved = {}
	local catalog

	before_each(function()
		saved.activeCatalog = _G.LrApplication.activeCatalog
		saved.known = prefs.knownTopLevelKeywords
		catalog = busyCatalog()
		_G.LrApplication.activeCatalog = function()
			return catalog
		end
	end)

	after_each(function()
		_G.LrApplication.activeCatalog = saved.activeCatalog
		prefs.knownTopLevelKeywords = saved.known
	end)

	it("applyAesthetic says the score was not saved instead of reporting it written", function()
		local written, warning = MetadataManager.applyAesthetic(photo, { score = 7.25, genre_label = "landscape" })

		assert.is_false(written)
		assert.is_truthy(warning:find("aesthetic score and genre were not saved", 1, true))
		assert.is_truthy(warning:find("Retrieve Metadata from Backend", 1, true))
	end)

	it("applyAesthetic still has nothing to say when there was nothing to write", function()
		local written, warning = MetadataManager.applyAesthetic(photo, nil)

		assert.is_false(written)
		assert.is_nil(warning)
		assert.are.equal(0, #catalog.gates)
	end)

	it("applyMetadata reports text and keywords it could not write, and keeps keywords off the root", function()
		local warnings = MetadataManager.applyMetadata(photo, {
			metadata = { title = "Title", caption = "Caption", alt_text = "Alt", keywords = { "Dog" } },
		}, nil, { useTopLevelKeyword = true, topLevelKeyword = "LrGeniusAI" })

		assert.is_true(containing(warnings, "title, caption and alt text were not saved"))
		assert.is_true(containing(warnings, "keywords were not saved"))
		-- The text gate and the top-level keyword's, and no third one: with
		-- their container missing, the keywords would have landed at the
		-- root of the keyword list.
		assert.are.equal(2, #catalog.gates)
		for _, gate in ipairs(catalog.gates) do
			-- Without a timeout a gate held by another task throws instead
			-- of waiting (#506); the top-level keyword's had none.
			assert.are.equal(Defaults.catalogWriteAccessOptions.timeout, gate.timeout)
		end
	end)

	it("applyMetadata opens no text gate when there is no text to write", function()
		local warnings = MetadataManager.applyMetadata(photo, { metadata = {} }, nil, {})

		assert.are.same({}, warnings)
		assert.are.equal(0, #catalog.gates)
	end)

	it("applySpecies reports species fields it could not write", function()
		local warnings = MetadataManager.applySpecies(
			photo,
			{ rank = "species", scientific_name = "Parus major", common_name = "Great Tit" },
			{ skipLinks = true }
		)

		assert.is_true(containing(warnings, "species identification was not saved"))
	end)
end)
