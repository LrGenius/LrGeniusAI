-- Photos that have some text but not all of it: which ones a run offers to
-- fill, what it asks the user, what it sends, and what it may write back.
--
-- The rule all of it serves: a run that keeps existing data only adds text. It
-- never replaces a title the user typed, and never spends a model request the
-- user was not told about.

require("Util")
require("Defaults")
requireSearchIndexAPI()
require("PhotoSelector")
require("TextGaps")

-- `text` is what Lightroom has: title, caption, altTextAccessibility, keywordTags.
local function newPhoto(name, text)
	text = text or {}
	return {
		name = name,
		text = text,
		getFormattedMetadata = function(_, key)
			return text[key] or ""
		end,
	}
end

local function names(photos)
	local out = {}
	for i, photo in ipairs(photos) do
		out[i] = photo.name
	end
	return out
end

describe("TextGaps", function()
	local saved, answer, requests, reads

	before_each(function()
		saved = {
			activeCatalog = _G.LrApplication.activeCatalog,
			request = SearchIndexAPI._request,
			requestMultipart = SearchIndexAPI._requestMultipart,
			catalogId = SearchIndexAPI.catalogIdForRequests,
			idsFor = SearchIndexAPI.getPhotoIdsForPhotos,
			inScope = PhotoSelector.getPhotosInScope,
			dialogs = _G.LrDialogs,
			json = _G.JSON,
			pathUtils = _G.LrPathUtils,
			prefs = _G.prefs,
		}
		answer, requests, reads = {}, {}, 0
		_G.JSON = require("JSON")
		_G.prefs = { backendServerUrl = "http://nas.local:19819" }
		SearchIndexAPI.catalogIdForRequests = function()
			return "cat_test"
		end
		SearchIndexAPI._request = function(_, _, body)
			table.insert(requests, body)
			if answer.err then
				return nil, answer.err
			end
			return answer
		end
		_G.LrApplication.activeCatalog = function()
			return {
				batchGetFormattedMetadata = function(_, photos, keys)
					reads = reads + 1
					local out = {}
					for _, photo in ipairs(photos) do
						out[photo] = {}
						for _, key in ipairs(keys) do
							out[photo][key] = photo.text[key]
						end
					end
					return out
				end,
			}
		end
	end)

	after_each(function()
		_G.LrApplication.activeCatalog = saved.activeCatalog
		SearchIndexAPI._request = saved.request
		SearchIndexAPI._requestMultipart = saved.requestMultipart
		SearchIndexAPI.catalogIdForRequests = saved.catalogId
		SearchIndexAPI.getPhotoIdsForPhotos = saved.idsFor
		PhotoSelector.getPhotosInScope = saved.inScope
		_G.LrDialogs = saved.dialogs
		_G.JSON = saved.json
		_G.LrPathUtils = saved.pathUtils
		_G.prefs = saved.prefs
	end)

	it("looks for the fields the run generates", function()
		assert.same(
			{ "title", "keywords" },
			TextGaps.requested({ generate_title = true, generate_caption = false, generate_keywords = true })
		)
	end)

	describe("find", function()
		it("names the fields empty in the index and in Lightroom", function()
			answer = { text_gaps = { a = { "title", "caption" }, b = { "title" } }, no_text = { "c" } }
			local a = newPhoto("a", { caption = "Typed by hand", title = "  " })
			-- Lightroom has the title, so the run has nothing to fill: offered
			-- anyway, the photo would come back on every run.
			local b = newPhoto("b", { title = "Typed by hand" })
			local c = newPhoto("c")
			local gaps, _, noText = TextGaps.find({ a, b, c }, { "a", "b", "c" }, { "title", "caption" })
			assert.same({ c = true }, noText)
			assert.same({ { photo = a, fields = { "title" } } }, gaps)
			assert.same({ "title", "caption" }, requests[1].text_fields)
			assert.same({ "metadata" }, requests[1].tasks)
			assert.is_false(requests[1].regenerate_metadata)
			assert.are.equal("cat_test", requests[1].catalog_id)
		end)

		it("asks for keywords the index lacks although Lightroom has some", function()
			answer = { text_gaps = { a = { "keywords" } }, no_text = {} }
			local a = newPhoto("a", { keywordTags = "Holiday" })
			assert.are.equal(1, #assert(TextGaps.find({ a }, { "a" }, { "keywords" })))
			-- Unless the import puts them into the index first.
			assert.same({}, TextGaps.find({ a }, { "a" }, { "keywords" }, { importFirst = true }))
		end)

		it("foresees the gaps the import before the run opens", function()
			answer = { text_gaps = {}, no_text = { "keyworded", "bare" } }
			local keyworded = newPhoto("keyworded", { keywordTags = "Holiday" })
			local photos, ids = { keyworded, newPhoto("bare") }, { "keyworded", "bare" }
			local fields = { "title", "keywords" }
			-- With keywords in the index, the run would skip the photo.
			assert.same(
				{ { photo = keyworded, fields = { "title" } } },
				TextGaps.find(photos, ids, fields, { importFirst = true })
			)
			-- Without the import both are generated from scratch.
			assert.same({}, TextGaps.find(photos, ids, fields))
		end)

		it("offers nothing with a backend that cannot fill gaps", function()
			answer = { photo_ids = { "a" } }
			assert.same({}, TextGaps.find({ newPhoto("a") }, { "a" }, { "title" }))
		end)

		it("passes a failed request on instead of reporting no gaps", function()
			answer = { err = "connection refused" }
			local gaps, err = TextGaps.find({ newPhoto("a") }, { "a" }, { "title" })
			assert.is_nil(gaps)
			assert.are.equal("connection refused", err)
		end)

		it("reads Lightroom in chunks and stops when canceled", function()
			local photos, ids = {}, {}
			answer = { text_gaps = {}, no_text = {} }
			for i = 1, 1201 do
				ids[i] = "p" .. i
				photos[i] = newPhoto(ids[i])
				answer.text_gaps[ids[i]] = { "title" }
			end
			assert.are.equal(1201, #assert(TextGaps.find(photos, ids, { "title" })))
			assert.are.equal(3, reads)
			local gaps, err = TextGaps.find(photos, ids, { "title" }, {
				isCanceled = function()
					return reads >= 4
				end,
			})
			assert.is_nil(gaps)
			assert.are.equal("canceled", err)
			assert.are.equal(4, reads)
		end)
	end)

	describe("the question", function()
		it("says how many photos and which fields", function()
			local title, info = TextGaps.describe({
				{ fields = { "title", "keywords" } },
				{ fields = { "title" } },
			})
			assert.matches("^2 photos ", title)
			assert.matches("title (2), keywords (1)", info, 1, true)
			assert.is_nil(info:find("caption", 1, true))
			assert.matches("^1 photo ", (TextGaps.describe({ { fields = { "alt_text" } } })))
		end)

		it("fills only on an explicit yes", function()
			for button, expected in pairs({ ok = "fill", other = "leave", cancel = "cancel" }) do
				_G.LrDialogs = {
					confirm = function()
						return button
					end,
				}
				assert.are.equal(expected, TextGaps.ask({ { fields = { "title" } } }))
			end
		end)
	end)

	it("reports partial photos of the whole catalog apart from the ones to process", function()
		local photos = { newPhoto("one"), newPhoto("two"), newPhoto("three") }
		PhotoSelector.getPhotosInScope = function()
			return photos
		end
		SearchIndexAPI.getPhotoIdsForPhotos = function()
			return { "one", "two", "three" }
		end
		answer = { photo_ids = { "three" }, text_gaps = { one = { "title" } }, no_text = { "three" } }
		local options = { enableMetadata = true, textFields = { "title" } }
		local ok, process, partial = SearchIndexAPI.getMissingPhotosFromIndex(options)
		assert.is_true(ok)
		assert.same({ "three" }, names(process))
		assert.are.equal(1, #partial.gaps)
		assert.same({ "one", "three" }, names(partial.photos))
		assert.same({ three = true }, partial.noText)

		-- A regenerating run, or one without metadata, names no fields.
		requests = {}
		local _, _, none = SearchIndexAPI.getMissingPhotosFromIndex({ enableMetadata = true, textFields = {} })
		assert.is_nil(none)
		assert.are.equal(1, #requests)
	end)

	describe("the request", function()
		it("carries what each photo has in Lightroom, on both routes", function()
			answer = { status = "processed", success_count = 1 }
			local entry = function(id, filled)
				return { photoId = id, filePath = "/p/" .. id .. ".jpg", options = { filled_fields = filled } }
			end
			SearchIndexAPI.analyzeAndIndexPhotosByReference(
				{ entry("a", { "title" }), entry("b", {}) },
				{ tasks = { "metadata" }, regenerate_metadata = false, fill_missing_fields = true, run_id = "r1" }
			)
			assert.are.equal("true", requests[1].fill_missing_fields)
			assert.are.equal("r1", requests[1].run_id)
			assert.same({ "title" }, requests[1].images[1].filled_fields)
			assert.same({}, requests[1].images[2].filled_fields)

			SearchIndexAPI.analyzeAndIndexPhotoByReference("a", "/p/a.jpg", {
				fill_missing_fields = true,
				filled_fields = { "caption" },
				run_id = "r1",
			})
			assert.are.equal("r1", requests[2].run_id)
			assert.are.equal("true", requests[2].fill_missing_fields)
			assert.are.equal('["caption"]', requests[2].filled_fields)
		end)

		it("carries it with an uploaded photo too", function()
			_G.LrPathUtils = {
				leafName = function(path)
					return (path:match("[^/]+$"))
				end,
				extension = function(name)
					return (name:match("%.([^.]+)$"))
				end,
			}
			local sent = {}
			SearchIndexAPI._requestMultipart = function(_, chunks)
				for _, chunk in ipairs(chunks) do
					sent[chunk.name] = chunk.value
				end
				return { status = "processed", success_count = 1 }
			end
			SearchIndexAPI.analyzeAndIndexPhoto("a", "/tmp/a.jpg", {
				regenerate_metadata = false,
				fill_missing_fields = true,
				filled_fields = { "title", "alt_text" },
				run_id = "r1",
			})
			assert.are.equal("true", sent.fill_missing_fields)
			assert.are.equal('["title","alt_text"]', sent.filled_fields)
			assert.are.equal("r1", sent.run_id)
		end)

		it("does not fill unless the run says so", function()
			answer = { status = "processed", success_count = 1 }
			SearchIndexAPI.analyzeAndIndexPhotoByReference("a", "/p/a.jpg", {})
			assert.are.equal("false", requests[1].fill_missing_fields)
			assert.is_nil(requests[1].filled_fields)
		end)
	end)

	it("lists the title, caption and alt text Lightroom has, never the keywords", function()
		assert.same(
			{ "title", "alt_text" },
			TextGaps.inLightroom(
				newPhoto("a", { title = "T", caption = " ", altTextAccessibility = "A", keywordTags = "K" })
			)
		)
	end)

	describe("writable", function()
		local all = { "title", "caption", "alt_text", "keywords" }
		local stored = { title = "Index", caption = "Index", alt_text = "Index", keywords = { "index" } }

		it("keeps a title edited in Lightroom after an earlier run", function()
			local photo = newPhoto("a", { title = "Edited by hand", keywordTags = "Holiday" })
			local flags, any =
				TextGaps.writable(photo, { metadata = stored, generated_fields = { "caption" } }, all, false)
			assert.same({ title = false, caption = true, alt_text = true, keywords = false }, flags)
			assert.is_true(any)
		end)

		it("keeps a virtual copy's own title when the master's was generated", function()
			local copy = newPhoto("copy", { title = "Black and white", keywordTags = "Holiday" })
			local response = { metadata = stored, generated_fields = { "title", "keywords" } }
			local flags = TextGaps.writable(copy, response, { "title", "keywords" }, false, true)
			assert.same({ title = false, caption = false, alt_text = false, keywords = true }, flags)
			-- With no text in the index before, "Write" decides, as it always did.
			assert.is_true((TextGaps.writable(copy, response, { "title" }, false, false)).title)
		end)

		it("says when there is nothing to write", function()
			local photo = newPhoto("a", { title = "Edited by hand" })
			local _, any = TextGaps.writable(
				photo,
				{ metadata = { title = "Index" }, generated_fields = {} },
				{ "title", "caption" },
				false
			)
			assert.is_false(any)
		end)

		it("never writes a field the user did not select", function()
			local flags = TextGaps.writable(
				newPhoto("a"),
				{ metadata = stored, generated_fields = { "title" } },
				{ "caption" },
				false
			)
			assert.same({ title = false, caption = true, alt_text = false, keywords = false }, flags)
		end)

		it("writes every selected field when regenerating or with an older backend", function()
			local photo = newPhoto("a", { title = "Edited by hand" })
			local selected = { title = true, caption = true, alt_text = false, keywords = false }
			local fields = { "title", "caption" }
			assert.same(
				selected,
				(TextGaps.writable(photo, { metadata = stored, generated_fields = {} }, fields, true))
			)
			assert.same(selected, (TextGaps.writable(photo, { metadata = stored }, fields, false)))
		end)
	end)

	it("discards from the index only what the run generated", function()
		local response = { generated_fields = { "title" } }
		assert.same({ "title" }, TextGaps.discarded(response, false, false))
		assert.same({ "title", "species" }, TextGaps.discarded(response, false, true))
		assert.is_nil(TextGaps.discarded(response, true, true))
		assert.is_nil(TextGaps.discarded({}, false, true))
		-- With custom fields never nil: that would also forget which keywords
		-- of earlier runs are the plug-in's.
		assert.same({ "title", "custom_fields" }, TextGaps.discarded(response, false, false, true))
		assert.same(
			{ "title", "caption", "alt_text", "keywords", "species", "custom_fields" },
			TextGaps.discarded(response, true, true, true)
		)

		assert.is_true(SearchIndexAPI.removePhotoMetadata("a", { "title" }))
		assert.same({ photo_id = "a", fields = { "title" } }, requests[1])
		-- Nothing generated, nothing to remove. Sent without fields, the
		-- request would clear everything.
		assert.is_true(SearchIndexAPI.removePhotoMetadata("a", {}))
		assert.are.equal(1, #requests)
	end)
end)
