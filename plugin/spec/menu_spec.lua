-- Unit tests for the plug-in's menus (Info.lua): Lightroom shows an entry whose
-- file is missing and only fails when it is clicked.
--
-- Run from the repo root with:  busted

local PLUGIN_DIR = "plugin/LrGeniusAI.lrdevplugin/"

local function readFile(name)
	local file = io.open(PLUGIN_DIR .. name, "r")
	if not file then
		return nil
	end
	local text = file:read("*a")
	file:close()
	return text
end

describe("Info.lua menus", function()
	local info = dofile(PLUGIN_DIR .. "Info.lua")

	it("point at files that exist, each once per menu", function()
		for _, menu in ipairs({ "LrLibraryMenuItems", "LrExportMenuItems", "LrHelpMenuItems" }) do
			local seen = {}
			assert.is_true(#info[menu] > 0, menu)
			for _, item in ipairs(info[menu]) do
				assert.is_truthy(readFile(item.file), item.file .. " is missing")
				assert.is_nil(seen[item.file], item.file .. " is listed twice in " .. menu)
				seen[item.file] = true
			end
		end
	end)

	it("keep the everyday menu short and free of developer tools", function()
		assert.is_true(#info.LrLibraryMenuItems <= 8)
		for _, menu in ipairs({ "LrLibraryMenuItems", "LrHelpMenuItems" }) do
			for _, item in ipairs(info[menu]) do
				assert.is_nil(item.title:find("Developer", 1, true), item.title)
			end
		end
	end)

	it("leave the tasks started by a button to files that exist", function()
		local names = 0
		for name in readFile("PluginInfoDialogSections.lua"):gmatch('runTaskFile%("([^"]+)"%)') do
			names = names + 1
			assert.is_truthy(readFile(name), name .. " is missing")
		end
		assert.is_true(names >= 2)
	end)
end)

describe("Tag & Describe's advanced options", function()
	it("puts back every field it shows when it is cancelled", function()
		local source = readFile("TaskAnalyzeAndIndex.lua")
		local keys = {}
		for key in source:match("local ADVANCED_KEYS = (%b{})"):gmatch('"([^"]+)"') do
			keys[key] = true
		end
		local dialog = source:match("\nlocal function showAdvancedOptionsDialog.-\nend\n")
		assert.is_truthy(dialog)
		local fields = 0
		for key in dialog:gmatch('value = bind%("([^"]+)"%)') do
			fields = fields + 1
			assert.is_true(keys[key] == true, key .. " is not in ADVANCED_KEYS")
		end
		assert.is_true(fields > 15)
	end)
end)
