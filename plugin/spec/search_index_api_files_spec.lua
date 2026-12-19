-- SearchIndexAPI is one table built by several files (see the head of
-- APISearchIndex.lua). Nothing else notices when Init.lua does not load one of
-- them, or when a function is missing: in Lightroom the first call fails with
-- "attempt to call field ... (a nil value)", in the middle of a task.
local lfs = require("lfs") -- a dependency of busted itself

local PLUGIN_DIR = "plugin/LrGeniusAI.lrdevplugin"

local function read(name)
	local file = assert(io.open(PLUGIN_DIR .. "/" .. name, "r"))
	local text = file:read("*a")
	file:close()
	return text
end

--- The file without its comments, which may name functions that are gone.
local function code(name)
	return (read(name):gsub("%-%-[^\n]*", ""))
end

local function luaFiles()
	local names = {}
	for name in lfs.dir(PLUGIN_DIR) do
		if name:match("%.lua$") then
			names[#names + 1] = name
		end
	end
	table.sort(names)
	return names
end

describe("the files of SearchIndexAPI", function()
	it("are all loaded by Init.lua, the core first", function()
		local loaded, order = {}, {}
		for module in code("Init.lua"):gmatch('require%("(API%w+)"%)') do
			loaded[module .. ".lua"] = true
			order[#order + 1] = module
		end
		assert.are.equal("APISearchIndex", order[1])
		for _, name in ipairs(luaFiles()) do
			if name:match("^API") then
				assert.is_true(loaded[name] == true, name .. " is not loaded by Init.lua")
			end
		end
	end)

	it("define each function once", function()
		local definedIn = {}
		for _, name in ipairs(luaFiles()) do
			for fn in ("\n" .. code(name)):gmatch("\nfunction SearchIndexAPI%.([%w_]+)") do
				assert.is_nil(definedIn[fn], fn .. " is defined in " .. tostring(definedIn[fn]) .. " and " .. name)
				definedIn[fn] = name
			end
		end
		assert.is_not_nil(definedIn._request)
	end)

	it("define everything the plugin uses", function()
		local api = requireSearchIndexAPI()
		local missing = {}
		for _, name in ipairs(luaFiles()) do
			for member in code(name):gmatch("%f[%w_]SearchIndexAPI%.([%w_]+)") do
				if api[member] == nil then
					missing[#missing + 1] = name .. ": SearchIndexAPI." .. member
				end
			end
		end
		assert.are.same({}, missing)
	end)

	it("keep the underscored members to themselves", function()
		local outside = {}
		for _, name in ipairs(luaFiles()) do
			if not name:match("^API") then
				for member in code(name):gmatch("%f[%w_]SearchIndexAPI%.(_[%w_]+)") do
					outside[#outside + 1] = name .. ": SearchIndexAPI." .. member
				end
			end
		end
		assert.are.same({}, outside)
	end)
end)
