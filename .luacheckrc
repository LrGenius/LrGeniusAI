std = "lua51"

-- Lightroom globals and project-specific globals
globals = {
    "import",
    "AestheticRefine",
    "EditLoop",
    "AgentBridge",
    "AgentCommands",
    "PluginTests",
    "LOC",
    "MAC_ENV",
    "WIN_ENV",
    "_PLUGIN",
    "prefs",
    "log",
    "JSON",
    "Util",
    "AiProviders",
    "ErrorHandler",
    "FindSimilarFaces",
    "IndexCleanup",
    "Info",
    "UpdateCheck",
    "Defaults",
    "KeywordConfigProvider",
    "LocalModelCatalog",
    "MetadataManager",
    "OnboardingWizard",
    "PhotoContextData",
    "PhotoSelector",
    "TextGaps",
    "CustomFields",
    "PluginInfoDialogSections",
    "PromptConfigProvider",
    "SearchIndexAPI",
    "SearchBrowser",
    "Secrets",
    "SkipPhotoContextDialog",
    "SpeciesLinks",
    "DevelopEditManager",
    "DevelopExperiments",
    "TaskUpdate"
}

-- Read-only Lightroom SDK namespaces
read_globals = {
    "LrApplication",
    "LrApplicationView",
    "LrBinding",
    "LrColor",
    "LrDate",
    "LrDevelopController",
    "LrDialogs",
    "LrErrors",
    "LrExportSession",
    "LrFileUtils",
    "LrFunctionContext",
    "LrHttp",
    "LrLocalization",
    "LrMD5",
    "LrPathUtils",
    "LrPrefs",
    "LrProgressScope",
    "LrShell",
    "LrStringUtils",
    "LrSystemInfo",
    "LrTasks",
    "LrView"
}

-- You can selectively ignore certain standard checks here if needed
ignore = {
    "212", -- Unused argument (e.g. in UI callbacks where you don't need 'view')
    "631", -- Line is too long
}
