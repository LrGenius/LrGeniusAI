-- The plug-in's log: what is always written, what only with "Detailed log" on,
-- and that a failed request is written once, with what one needs to find it.

local Log = require("Log")
local API = _G.requireSearchIndexAPI()

local function recorder()
	local lines = {}
	local sink = {}
	for _, level in ipairs({ "error", "warn", "info", "trace" }) do
		sink[level] = function(_, message)
			lines[#lines + 1] = level .. ": " .. message
		end
	end
	return sink, lines
end

describe("Log", function()
	it("writes errors, warnings and info lines whatever the switch says", function()
		local sink, lines = recorder()
		local logger = Log.new(sink, function()
			return false
		end)
		logger:error("a")
		logger:warn("b")
		logger:info("c")
		logger:trace("d")
		assert.are.same({ "error: a", "warn: b", "info: c" }, lines)
	end)

	it("follows the switch without a restart", function()
		local sink, lines = recorder()
		local detailed = false
		local logger = Log.new(sink, function()
			return detailed
		end)
		logger:trace("before")
		detailed = true
		logger:trace("after")
		assert.are.same({ "trace: after" }, lines)
		assert.is_true(logger:isDetailed())
	end)

	it("builds the text of a trace line only when it is written", function()
		local sink, lines = recorder()
		local detailed, built = false, 0
		local logger = Log.new(sink, function()
			return detailed
		end)
		local function describePhoto()
			built = built + 1
			return "dump"
		end
		logger:trace(describePhoto)
		assert.are.equal(0, built)
		detailed = true
		logger:trace(describePhoto)
		logger:trace(function()
			error("no such field")
		end)
		assert.are.equal("trace: dump", lines[1])
		assert.is_truthy(lines[2]:find("could not be described", 1, true))
	end)
end)

describe("the log of a request", function()
	local saved, lines, answer

	before_each(function()
		saved = { log = _G.log, LrHttp = _G.LrHttp, JSON = _G.JSON, url = _G.prefs.backendServerUrl }
		local sink
		sink, lines = recorder()
		_G.log = Log.new(sink, function()
			return true
		end)
		_G.JSON = {
			encode = function()
				return "{}"
			end,
			decode = function(_, text)
				return text == "ok" and { status = "success" } or { error = "it broke" }
			end,
		}
		_G.LrHttp = {
			get = function()
				return answer.body, { status = answer.status }
			end,
			post = function()
				return answer.body, { status = answer.status }
			end,
		}
		-- Another computer, so no db_path is added.
		_G.prefs.backendServerUrl = "http://studio:19819"
	end)

	after_each(function()
		_G.log, _G.LrHttp, _G.JSON = saved.log, saved.LrHttp, saved.JSON
		_G.prefs.backendServerUrl = saved.url
	end)

	it("names route, status and reason of a failure, once", function()
		answer = { status = 500, body = "bad" }
		local result, err = API._request("GET", "http://studio:19819/v1/search?term=secret")
		assert.is_nil(result)
		assert.are.equal("API request failed. HTTP status: 500 - it broke", err)
		assert.are.equal(1, #lines)
		assert.is_truthy(lines[1]:find("^error: GET /v1/search failed after .* 500 %- it broke$"))
	end)

	it("keeps a failure the caller expects out of the normal log", function()
		answer = { status = 404, body = "bad" }
		API._request("GET", "http://studio:19819/v1/agent/bridge", nil, nil, { quiet = true })
		assert.are.equal(1, #lines)
		assert.are.equal("trace:", lines[1]:match("^%a+:"))
	end)

	it("writes a success as a trace line, but not each poll", function()
		answer = { status = 200, body = "ok" }
		API._request("POST", "http://studio:19819/v1/cull", {})
		API._request("GET", "http://studio:19819/v1/jobs/abc")
		API._request("GET", "http://studio:19819/v1/ui/actions?page=people")
		assert.are.equal(1, #lines)
		assert.is_truthy(lines[1]:find("^trace: POST /v1/cull answered in"))
	end)
end)
