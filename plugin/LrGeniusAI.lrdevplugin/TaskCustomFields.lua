--[[
    Custom Fields: opens the page the backend serves at /v1/ui/custom-fields,
    where the user writes their own questions about photos and the answers they
    allow. The page saves by itself; the set to use is picked in Analyze &
    Index, so nothing has to stay open here.
]]

LrTasks.startAsyncTask(function()
	LrFunctionContext.callWithContext("CustomFields", function(context)
		LrDialogs.attachErrorDialogToFunctionContext(context)
		if not Util.waitForServerDialog() then
			return
		end
		-- Not logged with its address: the fragment carries the access token.
		log:info("Opening the custom fields page")
		LrHttp.openUrlInBrowser(SearchIndexAPI.getCustomFieldsUiUrl())
	end)
end)
