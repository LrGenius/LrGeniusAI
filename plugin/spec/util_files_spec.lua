-- Util is one table built by several files (see the head of Util.lua), like
-- SearchIndexAPI. A file that Init.lua does not load, or a helper that is
-- missing, would only show in Lightroom, in the middle of a task.
local lfs = require("lfs") -- a dependency of busted itself

local PLUGIN_DIR = "plugin/LrGeniusAI.lrdevplugin"

--- The file without its comments, which may name functions that are gone.
local function code(name)
	local file = assert(io.open(PLUGIN_DIR .. "/" .. name, "r"))
	local text = file:read("*a")
	file:close()
	return (text:gsub("%-%-[^\n]*", ""))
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

describe("the files of Util", function()
	it("are all loaded by Init.lua, the core first", function()
		local loaded, order = {}, {}
		for module in code("Init.lua"):gmatch('require%("(Util%w*)"%)') do
			loaded[module .. ".lua"] = true
			order[#order + 1] = module
		end
		assert.are.equal("Util", order[1])
		for _, name in ipairs(luaFiles()) do
			if name:match("^Util") then
				assert.is_true(loaded[name] == true, name .. " is not loaded by Init.lua")
			end
		end
	end)

	it("define each function once", function()
		local definedIn = {}
		for _, name in ipairs(luaFiles()) do
			for fn in ("\n" .. code(name)):gmatch("\nfunction Util%.([%w_]+)") do
				assert.is_nil(definedIn[fn], fn .. " is defined in " .. tostring(definedIn[fn]) .. " and " .. name)
				definedIn[fn] = name
			end
		end
		assert.is_not_nil(definedIn.trim)
	end)

	it("define everything the plugin uses", function()
		local missing = {}
		for _, name in ipairs(luaFiles()) do
			for member in code(name):gmatch("%f[%w_]Util%.([%w_]+)") do
				if Util[member] == nil then
					missing[#missing + 1] = name .. ": Util." .. member
				end
			end
		end
		assert.are.same({}, missing)
	end)
end)
