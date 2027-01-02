-- The saved prompts: which ones exist, which one is used, and storing a changed one.
-- Part of Util; what every file needs is in Util.lua.

---
-- Adds the prompts that ship with the plugin to the user's set, once each.
--
-- "Add it if it is missing" would put a preset the user deleted back on every
-- launch; "add it only on a fresh install" would never reach the people who
-- already have the plugin, who are exactly the ones a new preset is for. So
-- what is remembered is not which prompts exist but which have already been
-- offered: seeded once, then the user's set is theirs — edits stay edited and
-- deletions stay deleted.
--
-- @param prompts table|nil Map of prompt name -> instruction (the user's set).
-- @param seeded table|nil Map of prompt name -> true, the names already offered.
-- @param builtins table Array of `{ name = ..., instruction = ... }`, in order.
-- @return table The prompts, with any newly offered built-in added.
-- @return table The record of offered names, updated.
-- @return boolean Whether anything changed and the two are worth storing.
--
function Util.seedBuiltinPrompts(prompts, seeded, builtins)
	local result = prompts or {}
	local offered = seeded or {}
	local changed = prompts == nil or seeded == nil

	for _, preset in ipairs(builtins or {}) do
		if not offered[preset.name] then
			-- Only when the name is free: a user who wrote their own "Default"
			-- keeps it, and it is still marked as offered so this never runs
			-- against that name again.
			if result[preset.name] == nil then
				result[preset.name] = preset.instruction
			end
			offered[preset.name] = true
			changed = true
		end
	end

	return result, offered, changed
end

---
-- Builds the items for a prompt-picker popup menu, in a fixed order.
--
-- Three dialogs each built this list by iterating the prompts table with
-- `pairs`, whose order Lua does not define and which changes between runs.
-- With a single prompt that was invisible; the moment a second one shipped it
-- became a menu that reorders itself behind the user's back.
--
-- @param prompts table Map of prompt name -> instruction text (may be nil).
-- @param firstName string|nil A name to pin to the top (the default prompt).
-- @return table Array of `{ title = name, value = name }`, `firstName` first
--   and the rest alphabetically, compared case-insensitively so "beach" and
--   "Beach" do not depend on the locale's idea of order.
--
function Util.promptMenuItems(prompts, firstName)
	local names = {}
	for name in pairs(prompts or {}) do
		table.insert(names, name)
	end
	table.sort(names, function(a, b)
		if firstName ~= nil then
			if a == firstName then
				return b ~= firstName
			elseif b == firstName then
				return false
			end
		end
		local la, lb = string.lower(a), string.lower(b)
		if la == lb then
			return a < b
		end
		return la < lb
	end)

	local items = {}
	for _, name in ipairs(names) do
		table.insert(items, { title = name, value = name })
	end
	return items
end

---
-- Resolves a prompt name to one that actually exists in `prompts`.
--
-- The prompt picker is a popup_menu whose items are built from the prompt
-- table and whose value is the stored name. Nothing kept the two in step: a
-- prompt could vanish from the table (deleted, or -- see Util.storePromptText
-- -- emptied in a way that dropped its key) while `prefs.prompt` still named
-- it. The menu then has no item matching its value, and what Lightroom does
-- with that is platform-dependent: it may snap the selection to another
-- prompt, which reads as "my edit was not saved", or leave the bound value
-- nil, at which point the dialog's own observer writes `prompts[nil]`, and
-- "table index is nil" raised inside a binding callback takes Lightroom down
-- with it.
--
-- @param prompts table Map of prompt name -> instruction text (may be nil).
-- @param name string|nil The stored selection.
-- @param defaultName string|nil The name to prefer when the selection is gone.
-- @return string|nil A name present in `prompts`, or nil when it holds none.
--
function Util.resolvePromptName(prompts, name, defaultName)
	if type(prompts) ~= "table" then
		return nil
	end
	if type(name) == "string" and prompts[name] ~= nil then
		return name
	end
	if type(defaultName) == "string" and prompts[defaultName] ~= nil then
		return defaultName
	end
	-- Whatever is first in menu order, so the fallback matches what the user
	-- sees at the top of the picker rather than an arbitrary hash order.
	local items = Util.promptMenuItems(prompts, defaultName)
	if items[1] then
		return items[1].value
	end
	return nil
end

---
-- Stores a prompt's text under `name`, keeping the entry alive when the text
-- is empty.
--
-- Two Lua facts meet badly in the dialogs' `selectedPrompt` observer. Writing
-- nil into a table *removes* the key, so a prompt whose text the user cleared
-- stopped existing instead of becoming empty -- the entry disappeared, the
-- menu lost it, and the edit came back on the next open. And `t[nil] = v`
-- raises "table index is nil", so the same observer firing while no prompt is
-- selected throws from inside Lightroom's UI callback.
--
-- Emptying the field is a legitimate edit -- it means "no custom persona,
-- use the backend's own" -- so it is stored as an empty string, and
-- Util.promptForRequest is what turns that into an omitted field on the wire.
--
-- @param prompts table Map of prompt name -> instruction text.
-- @param name string|nil The prompt to write to.
-- @param text string|nil The new text; nil is stored as "".
-- @return boolean True when the text was stored.
--
function Util.storePromptText(prompts, name, text)
	if type(prompts) ~= "table" or type(name) ~= "string" or name == "" then
		return false
	end
	prompts[name] = type(text) == "string" and text or ""
	return true
end

---
-- The prompt text to put on the wire, or nil when there is nothing to send.
--
-- A blank custom prompt is not an instruction to give the model an empty
-- system prompt; it means the user wants no persona of their own. Every
-- backend route already falls back to its built-in default when the field is
-- absent, so blank is sent as absent.
--
-- @param text string|nil The prompt text from the dialog.
-- @return string|nil The trimmed text, or nil when it is blank.
--
function Util.promptForRequest(text)
	if type(text) ~= "string" then
		return nil
	end
	local trimmed = Util.trim(text)
	if trimmed == "" then
		return nil
	end
	return trimmed
end
