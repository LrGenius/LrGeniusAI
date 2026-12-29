-- Every combo box for free text has `immediate = true`. Without it, Lightroom
-- on Windows can leave typed text out of the bound property, so the dialog runs
-- with the old value and says nothing: Advanced Search ranked by aesthetic
-- score instead of using the typed term (#538).
--
-- Run from the repo root with:  busted

local lfs = require("lfs")

local PLUGIN_DIR = "plugin/LrGeniusAI.lrdevplugin"

-- Combo boxes that are not free text, by bound property.
local NOT_TEXT = {
	-- Its items carry values (numbers and "auto") that differ from their titles.
	timeDeltaSeconds = true,
}

local function read(path)
	local fh = assert(io.open(path, "r"), "cannot open " .. path)
	local text = fh:read("*a")
	fh:close()
	return text
end

describe("Combo boxes", function()
	it("take over typed text immediately", function()
		local found, missing = 0, {}
		for file in lfs.dir(PLUGIN_DIR) do
			if file:match("%.lua$") then
				for args in read(PLUGIN_DIR .. "/" .. file):gmatch("combo_box%((%b{})%)") do
					found = found + 1
					local key = args:match('value%s*=%s*bind%("([%w_]+)"%)')
					if not NOT_TEXT[key or ""] and not args:find("immediate%s*=%s*true") then
						table.insert(missing, file .. ": " .. tostring(key))
					end
				end
			end
		end
		assert.is_true(found >= 7, "found only " .. found .. " combo boxes")
		assert.are.same({}, missing)
	end)
end)
