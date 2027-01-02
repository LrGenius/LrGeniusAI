PromptConfigProvider = {}

function PromptConfigProvider.deletePrompt(props)
	local promptTitle = props.prompt
	if promptTitle == Defaults.defaultPromptName then
		LrDialogs.showError(
			LOC("$$$/LrGeniusAI/PromptConfig/DefaultPromptCannotDelete=Default prompt cannot be deleted.")
		)
		return nil
	end

	if
		LrDialogs.confirm(
			LOC("$$$/LrGeniusAI/PromptConfig/DeletePromptConfirm=Do you really want to delete the prompt")
				.. " "
				.. promptTitle
		) == "ok"
	then
		props.prompts[promptTitle] = nil
		-- Rebuilt rather than nil'd out of the array: clearing one slot of a
		-- Lua array leaves a hole, and the menu then stops at it, hiding every
		-- prompt after the deleted one.
		props.promptTitles = Util.promptMenuItems(props.prompts, Defaults.defaultPromptName)
		if props.promptTitleMenu then
			props.promptTitleMenu.items = props.promptTitles
		end

		-- Before the menu is asked to show it: the selection has to name a
		-- prompt that is still there, or the picker is left with a value none
		-- of its items carry. Util.resolvePromptName has what that costs.
		props.prompt = Util.resolvePromptName(props.prompts, props.prompt, Defaults.defaultPromptName)
		props.selectedPrompt = (props.prompt ~= nil and props.prompts[props.prompt]) or ""
	end
end

function PromptConfigProvider.addPrompt(props)
	local f = LrView.osFactory()
	local bind = LrView.bind
	local share = LrView.share

	local propertyTable = {}

	local dialogView = f:column({
		bind_to_object = propertyTable,
		f:row({
			f:static_text({
				width = share("labelWidth"),
				title = LOC("$$$/LrGeniusAI/PromptConfig/PromptName=Prompt name"),
			}),
			f:edit_field({
				value = bind("name"),
				width = 500,
			}),
		}),
		f:row({
			f:static_text({
				width = share("labelWidth"),
				title = LOC("$$$/LrGeniusAI/PromptConfig/PromptField=Prompt"),
			}),
			f:scrolled_view({
				horizontal_scroller = false,
				vertical_scroller = true,
				width = 500,
				f:edit_field({
					value = bind("prompt"),
					width = 480,
					height_in_lines = 30,
					wraps = true,
				}),
			}),
		}),
	})

	local result = LrDialogs.presentModalDialog({
		title = LOC("$$$/LrGeniusAI/PromptConfig/AddNewPrompt=Add new prompt"),
		contents = dialogView,
	})

	if result == "ok" then
		-- A name is what the prompt is stored and selected under, so an empty
		-- one is not a prompt with no name: `prompts[nil] = text` raises
		-- "table index is nil" from inside the dialog's button action, and an
		-- empty string would add a nameless entry to the picker.
		local name = Util.trim(propertyTable.name or "")
		if name == "" then
			LrDialogs.message(
				"The prompt needs a name.",
				"Give the prompt a name and add it again — the name is what the Template menu lists it under.",
				"warning"
			)
			return nil
		end

		Util.storePromptText(props.prompts, name, propertyTable.prompt)
		props.prompt = name
		props.selectedPrompt = props.prompts[name]
		props.promptTitles = Util.promptMenuItems(props.prompts, Defaults.defaultPromptName)
		if props.promptTitleMenu then
			props.promptTitleMenu.items = props.promptTitles
		end
		return name
	end

	return nil
end
