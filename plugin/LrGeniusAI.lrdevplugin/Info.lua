Info = {}

Info.MAJOR = 9
Info.MINOR = 9
Info.REVISION = 9
Info.BUILD = 99991212
Info.VERSION = { major = Info.MAJOR, minor = Info.MINOR, revision = Info.REVISION, build = Info.BUILD }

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

	LrLibraryMenuItems = {
		{
			title = LOC("$$$/LrGeniusAI/Menu/AnalyzeAndIndex=Analyze & Index Photos..."),
			file = "TaskAnalyzeAndIndex.lua",
		},
		{
			title = LOC("$$$/LrGeniusAI/Info/AiEditPhotosTitle=AI Edit Photos..."),
			file = "TaskAiEditPhotos.lua",
		},
		{
			title = LOC("$$$/LrGeniusAI/Menu/AdvancedSearch=Advanced Search..."),
			file = "TaskSemanticSearch.lua",
		},
		{
			title = "Search (browser)...",
			file = "TaskSearchBrowser.lua",
		},
		{
			title = LOC("$$$/LrGeniusAI/Menu/FindSimilarImages=Find Similar Images..."),
			file = "TaskFindSimilarImages.lua",
		},
		{
			title = LOC("$$$/LrGeniusAI/Menu/CullPhotos=Cull Similar Photos..."),
			file = "TaskCullPhotos.lua",
		},
		{
			title = "Learn My Culling Style...",
			file = "TaskLearnCullingStyle.lua",
		},
		{
			title = LOC("$$$/LrGeniusAI/Menu/RetrieveMetadata=Retrieve Metadata from Backend..."),
			file = "TaskRetrieveMetadata.lua",
		},
		{
			title = LOC("$$$/LrGeniusAI/Menu/People=People..."),
			file = "TaskPeople.lua",
		},
		{
			title = "Chat with Your Catalog...",
			file = "TaskChat.lua",
		},
		{
			title = "Custom Fields...",
			file = "TaskCustomFields.lua",
		},
		{
			title = LOC("$$$/LrGeniusAI/Menu/FindSimilarFaces=Find Similar Faces..."),
			file = "TaskFindSimilarFaces.lua",
		},
	},

	LrExportMenuItems = {
		{
			title = LOC("$$$/LrGeniusAI/Menu/AnalyzeAndIndex=Analyze & Index Photos..."),
			file = "TaskAnalyzeAndIndex.lua",
		},
		{
			title = LOC("$$$/LrGeniusAI/Info/AiEditPhotosTitle=AI Edit Photos..."),
			file = "TaskAiEditPhotos.lua",
		},
		{
			title = LOC("$$$/LrGeniusAI/Menu/AdvancedSearch=Advanced Search..."),
			file = "TaskSemanticSearch.lua",
		},
		{
			title = "Search (browser)...",
			file = "TaskSearchBrowser.lua",
		},
		{
			title = LOC("$$$/LrGeniusAI/Menu/FindSimilarImages=Find Similar Images..."),
			file = "TaskFindSimilarImages.lua",
		},
		{
			title = LOC("$$$/LrGeniusAI/Menu/CullPhotos=Cull Similar Photos..."),
			file = "TaskCullPhotos.lua",
		},
		{
			title = "Learn My Culling Style...",
			file = "TaskLearnCullingStyle.lua",
		},
		{
			title = LOC("$$$/LrGeniusAI/Menu/RetrieveMetadata=Retrieve Metadata from Backend..."),
			file = "TaskRetrieveMetadata.lua",
		},
		{
			title = LOC("$$$/LrGeniusAI/Menu/People=People..."),
			file = "TaskPeople.lua",
		},
		{
			title = "Chat with Your Catalog...",
			file = "TaskChat.lua",
		},
		{
			title = "Custom Fields...",
			file = "TaskCustomFields.lua",
		},
		{
			title = LOC("$$$/LrGeniusAI/Menu/FindSimilarFaces=Find Similar Faces..."),
			file = "TaskFindSimilarFaces.lua",
		},
	},

	LrHelpMenuItems = {
		{
			title = "Developer: Run Automated Tests...",
			file = "TaskAutomatedTests.lua",
		},
		{
			title = LOC("$$$/LrGeniusAI/Menu/ImportMetadata=Import Metadata from Catalog..."),
			file = "TaskImportMetadata.lua",
		},
		{
			title = LOC("$$$/LrGeniusAI/Menu/ExportCullFixture=Export Culling Fixture..."),
			file = "TaskExportCullFixture.lua",
		},
		{
			title = "Add Missing Search Previews...",
			file = "TaskFillSearchPreviews.lua",
		},
		{
			title = LOC("$$$/LrGeniusAI/Training/MenuItem=Save Edits as AI Training Examples..."),
			file = "TaskTrainFromEdits.lua",
		},
		{
			title = LOC("$$$/LrGeniusAI/Menu/DeduplicateKeywords=Deduplicate Keyword Synonyms..."),
			file = "TaskDeduplicateKeywords.lua",
		},
		{
			title = "Developer: Run Develop-Settings Experiments...",
			file = "TaskDevelopExperiments.lua",
		},
	},

	LrShutdownApp = "ShutdownApp.lua",
}
