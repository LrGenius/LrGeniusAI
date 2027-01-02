-- Unit tests for the search history the backend keeps
-- (SearchIndexAPI.getSearchHistory in APISearch.lua).

_G.requireSearchIndexAPI()

describe("SearchIndexAPI.getSearchHistory", function()
	local api, savedPrefs, savedRequest, calls, answer

	before_each(function()
		api = _G.SearchIndexAPI
		savedPrefs, savedRequest = _G.prefs, api._request
		calls = {}
		api._request = function(method, _, body)
			calls[#calls + 1] = { method = method, body = body }
			return answer.result, answer.err
		end
	end)

	after_each(function()
		_G.prefs, api._request = savedPrefs, savedRequest
	end)

	it("reads the backend's list", function()
		_G.prefs = {}
		answer = { result = { terms = { "heron" } } }
		assert.are.same({ "heron" }, api.getSearchHistory())
		assert.are.same({ { method = "GET" } }, calls)
	end)

	it("hands the plug-in's own list over once", function()
		_G.prefs = { searchHistory = { "owl" } }
		answer = { result = { terms = { "heron", "owl" } } }
		assert.are.same({ "heron", "owl" }, api.getSearchHistory())
		assert.are.same({ { method = "POST", body = { terms = { "owl" } } } }, calls)
		assert.is_nil(_G.prefs.searchHistory)
	end)

	it("keeps the old list when the hand-over fails", function()
		_G.prefs = { searchHistory = { "owl" } }
		answer = { err = "HTTP 500" }
		assert.are.same({ "owl" }, api.getSearchHistory())
		assert.are.same({ "owl" }, _G.prefs.searchHistory)
	end)
end)
