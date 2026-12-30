Info = {}

Info.MAJOR = 9
Info.MINOR = 9
Info.REVISION = 9
Info.BUILD = 99991212
Info.VERSION = { major = Info.MAJOR, minor = Info.MINOR, revision = Info.REVISION, build = Info.BUILD }

-- The everyday actions, in the order a shoot goes through them. Shown twice: in
-- Library > Plug-in Extras and in File > Plug-in Extras. Anything needed only
-- now and then goes into LrHelpMenuItems, and developer tools into the Plug-in
-- Manager (PluginInfoDialogSections.lua), so this list stays short.
local function everydayMenuItems()
	return {
		{ title = "Tag & Describe Photos...", file = "TaskAnalyzeAndIndex.lua" },
		{ title = "AI Edit Photos...", file = "TaskAiEditPhotos.lua" },
		{ title = "Search Photos...", file = "TaskSemanticSearch.lua" },
		{ title = "Find Similar Photos...", file = "TaskFindSimilarImages.lua" },
		{ title = "Cull Similar Photos...", file = "TaskCullPhotos.lua" },
		{ title = "People...", file = "TaskPeople.lua" },
		{ title = "Chat with Your Catalog...", file = "TaskChat.lua" },
	}
end

return {

	LrSdkVersion = 14.0,
	LrSdkMinimumVersion = 14.0,
	LrToolkitIdentifier = "LrGeniusAI",
	LrPluginName = "LrGeniusAI",
	LrInitPlugin = "Init.lua",
	LrPluginInfoProvider = "PluginInfo.lua",
	LrPluginInfoURL = "https://github.com/LrGenius",

	VERSION = Info.VERSION,

	LrMetadataProvider = "MetadataProvider.lua",
	LrMetadataTagsetFactory = "MetadataTagset.lua",

	LrLibraryMenuItems = everydayMenuItems(),
	LrExportMenuItems = everydayMenuItems(),

	LrHelpMenuItems = {
		{ title = "Custom Fields...", file = "TaskCustomFields.lua" },
		{ title = "Learn My Culling Style...", file = "TaskLearnCullingStyle.lua" },
		{ title = "Save Edits as AI Training Examples...", file = "TaskTrainFromEdits.lua" },
		{ title = "Deduplicate Keyword Synonyms...", file = "TaskDeduplicateKeywords.lua" },
		{ title = "Import Metadata from Catalog...", file = "TaskImportMetadata.lua" },
		{ title = "Restore Saved AI Metadata...", file = "TaskRetrieveMetadata.lua" },
		{ title = "Add Missing Search Previews...", file = "TaskFillSearchPreviews.lua" },
	},

	LrShutdownApp = "ShutdownApp.lua",
}
