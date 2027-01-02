-- TaskAnalyzeAndIndex.lua
-- Unified task for analyzing photos with AI metadata and indexing them.
-- Combines the old TaskAnalyzeImage and TaskManageIndex into one streamlined workflow.

-- What "Advanced options..." can change, in the order Cancel puts it back.
-- A control added to that dialog needs its property here.
local ADVANCED_KEYS = {
	"customFieldSet",
	"useKeywordHierarchy",
	"useCatalogKeywordStructure",
	"useTopLevelKeyword",
	"topLevelKeyword",
	"bilingualKeywords",
	"keywordSecondaryLanguage",
	"keywordAliases",
	"keywordVocabulary",
	"speciesPrefilter",
	"speciesKeywords",
	"speciesLinkLang",
	"temperature",
	"reasoningEffort",
	"maxTokens",
	"replaceSS",
	"prompts",
	"promptTitles",
	"prompt",
	"selectedPrompt",
	"submitKeywords",
	"submitFaceNames",
	"submitFolderName",
	"submitGps",
	"showPhotoContextDialog",
	"saveDataToCatalog",
	"enableImportBeforeIndex",
	"regenerateMetadata",
	"appendMetadata",
}

---
-- Everything the first dialog leaves out: the settings most people set once or
-- never. Works on the same property table, so "Start" there saves these too;
-- cancelling puts back what was there when this dialog opened.
--
-- @param props table The property table of showAnalyzeAndIndexDialog.
-- @param loadCustomFieldSets function Reads the custom field sets again.
--
local function showAdvancedOptionsDialog(props, loadCustomFieldSets)
	local f = LrView.osFactory()
	local bind = LrView.bind
	local share = LrView.share

	-- Copied, not referenced: `prompts` is edited in place.
	local before = {}
	for _, key in ipairs(ADVANCED_KEYS) do
		before[key] = Util.deepcopy(props[key])
	end

	-- Made anew each time: a view belongs to one dialog.
	props.promptTitleMenu = f:popup_menu({
		items = bind("promptTitles"),
		value = bind("prompt"),
	})

	local contents = f:column({
		bind_to_object = props,
		spacing = f:control_spacing(),
		width = 650, -- Fixed width for predictability

		f:tab_view({
			fill_horizontal = 1,

			f:tab_view_item({
				title = "Keywords",
				identifier = "keywords",

				f:group_box({
					title = "Custom fields",
					fill_horizontal = 1,
					f:row({
						f:static_text({
							title = "Custom fields:",
							width = share("labelWidth"),
						}),
						f:popup_menu({
							value = bind("customFieldSet"),
							items = bind("customFieldItems"),
							enabled = bind("customFieldsLoaded"),
							width_in_chars = 20,
							tooltip = "Your own questions about each photo. The answers are written as keywords.",
						}),
						f:push_button({
							title = "Edit...",
							tooltip = "Opens the page for custom fields in your browser.",
							action = function()
								LrHttp.openUrlInBrowser(SearchIndexAPI.getCustomFieldsUiUrl())
							end,
						}),
						f:push_button({
							title = "Reload",
							tooltip = "Shows sets you have added in the browser since this dialog opened.",
							action = function()
								LrTasks.startAsyncTask(loadCustomFieldSets)
							end,
						}),
					}),
					f:static_text({
						title = bind("customFieldProblem"),
						text_color = LrColor(0.8, 0, 0),
						size = "small",
						wrap = true,
						width = 400,
						height_in_lines = 2,
						visible = bind({
							key = "customFieldProblem",
							transform = function(value)
								return value ~= nil and value ~= ""
							end,
						}),
					}),
				}),

				f:group_box({
					title = LOC("$$$/LrGeniusAI/AnalyzeAndIndex/HierarchyOptions=Hierarchy & Language"),
					fill_horizontal = 1,
					f:row({
						f:static_text({
							title = LOC(
								"$$$/lrc-ai-assistant/PluginInfoDialogSections/useKeywordHierarchy=Keyword Hierarchy:"
							),
							width = share("labelWidth"),
						}),
						f:checkbox({
							value = bind("useKeywordHierarchy"),
							title = LOC("$$$/LrGeniusAI/UI/EnableHierarchy=Enable"),
						}),
						f:push_button({
							enabled = bind("useKeywordHierarchy"),
							title = LOC(
								"$$$/lrc-ai-assistant/PluginInfoDialogSections/editKeywordHierarchy=Edit categories"
							),
							action = function()
								KeywordConfigProvider.showKeywordCategoryDialog()
							end,
						}),
					}),
					f:row({
						f:spacer({ width = share("labelWidth") }),
						f:checkbox({
							value = bind("useCatalogKeywordStructure"),
							title = LOC("$$$/LrGeniusAI/UI/UseCatalogKeywordStructure=Use existing catalog structure"),
						}),
					}),
					f:row({
						f:static_text({
							title = LOC(
								"$$$/lrc-ai-assistant/PluginInfoDialogSections/useTopLevelKeyword=Top-level Keyword:"
							),
							width = share("labelWidth"),
						}),
						f:checkbox({ value = bind("useTopLevelKeyword") }),
						f:combo_box({
							value = bind("topLevelKeyword"),
							immediate = true,
							-- The ones used recently first, then every other
							-- top-level keyword LrGeniusAI knows about.
							items = Util.historyItems(prefs.topLevelKeywordHistory, prefs.knownTopLevelKeywords),
							width_in_chars = 20,
							enabled = bind("useTopLevelKeyword"),
						}),
					}),
					f:row({
						f:static_text({
							title = LOC("$$$/LrGeniusAI/UI/BilingualKeywords=Bilingual Keywords:"),
							width = share("labelWidth"),
						}),
						f:checkbox({ value = bind("bilingualKeywords"), enabled = bind("generateKeywords") }),
						f:combo_box({
							value = bind("keywordSecondaryLanguage"),
							immediate = true,
							items = Defaults.generateLanguages,
							enabled = bind("bilingualKeywords"),
							width = 160,
						}),
					}),
					f:row({
						f:static_text({
							title = LOC("$$$/LrGeniusAI/UI/KeywordAliases=Keyword aliases:"),
							width = share("labelWidth"),
						}),
						f:checkbox({
							value = bind("keywordAliases"),
							title = LOC(
								"$$$/LrGeniusAI/UI/KeywordAliasesDescription=Reduce catalog clutter by reusing existing keywords"
							),
							enabled = bind("generateKeywords"),
						}),
					}),
					f:row({
						f:static_text({
							title = "Catalog vocabulary:",
							width = share("labelWidth"),
						}),
						f:popup_menu({
							value = bind("keywordVocabulary"),
							items = AiProviders.KEYWORD_VOCABULARY_ITEMS,
							enabled = bind("generateKeywords"),
							tooltip = "Sends your catalog's most-used keywords with every photo, so the model "
								.. "reuses existing terms instead of inventing near-synonyms.",
						}),
					}),
					f:row({
						f:spacer({ width = share("labelWidth") }),
						f:static_text({
							title = bind("keywordVocabularyHint"),
							size = "small",
							wrap = true,
							-- Sized for the longer hint up front: the view is laid
							-- out once, and the hint changes with the model.
							height_in_lines = 2,
							width = 300,
						}),
					}),
				}),

				f:group_box({
					title = "Animals and plants",
					fill_horizontal = 1,
					f:row({
						f:spacer({ width = 20 }),
						f:checkbox({
							value = bind("speciesPrefilter"),
							title = LOC(
								"$$$/LrGeniusAI/AnalyzeAndIndex/SpeciesPrefilter=Only where an animal or plant is detected (much faster)"
							),
							enabled = bind("enableSpecies"),
						}),
					}),
					f:row({
						f:spacer({ width = 20 }),
						f:checkbox({
							value = bind("speciesKeywords"),
							title = LOC(
								"$$$/LrGeniusAI/AnalyzeAndIndex/SpeciesKeywords=Also write the taxonomy as keywords"
							),
							enabled = bind("enableSpecies"),
						}),
					}),
					-- The identification is language-independent; this only picks
					-- which Wikipedia edition the Metadata panel's link opens,
					-- and which language iNaturalist reports the common name in.
					f:row({
						f:spacer({ width = 20 }),
						f:static_text({
							title = LOC("$$$/LrGeniusAI/AnalyzeAndIndex/SpeciesLinkLang=Look-up links in:"),
							enabled = bind("enableSpecies"),
						}),
						f:popup_menu({
							value = bind("speciesLinkLang"),
							items = Defaults.speciesLinkLanguages,
							enabled = bind("enableSpecies"),
						}),
					}),
				}),
			}),

			f:tab_view_item({
				title = "AI & Prompt",
				identifier = "ai",

				-- Only the language model has these. Search, faces and species
				-- run without one.
				f:group_box({
					title = "AI model",
					fill_horizontal = 1,
					-- Which of the two settings below reaches the model
					-- depends on the provider: see AiProviders.appliesTemperature.
					f:row({
						f:static_text({
							title = LOC("$$$/LrGeniusAI/AnalyzeAndIndex/Temperature=Temperature:"),
							width = share("labelWidth"),
						}),
						f:slider({
							value = bind("temperature"),
							enabled = bind({
								key = "modelKey",
								transform = function(v)
									return AiProviders.appliesTemperature(v)
								end,
							}),
							min = 0.0,
							max = 0.5,
							integral = false,
							width = 300,
						}),
						f:static_text({
							title = bind({
								key = "temperature",
								transform = function(v)
									return string.format("%.2f", tonumber(v) or 0)
								end,
							}),
							width = 40,
						}),
					}),
					f:row({
						f:static_text({
							title = "Analysis depth:",
							width = share("labelWidth"),
						}),
						f:popup_menu({
							value = bind("reasoningEffort"),
							items = Defaults.reasoningEffortItems,
							enabled = bind({
								key = "modelKey",
								transform = function(v)
									return AiProviders.appliesReasoningEffort(v)
								end,
							}),
							width = 300,
						}),
					}),
					f:row({
						f:static_text({
							title = "",
							width = share("labelWidth"),
						}),
						f:static_text({
							title = bind({
								key = "modelKey",
								transform = function(v)
									return AiProviders.generationSettingsHint(v)
								end,
							}),
							size = "small",
							wrap = true,
							-- Sized for the longest hint up front: the view is laid
							-- out once, and the hint changes with the model.
							height_in_lines = 2,
							width = 300,
						}),
					}),
					f:row({
						f:static_text({
							title = LOC("$$$/LrGeniusAI/AnalyzeAndIndex/MaxTokens=Max Tokens:"),
							width = share("labelWidth"),
						}),
						f:edit_field({
							value = bind("maxTokens"),
							width = 80,
							min = 256,
							max = 32768,
							increment = 256,
						}),
					}),
					f:row({
						f:spacer({ width = share("labelWidth") }),
						f:checkbox({
							value = bind("replaceSS"),
							title = LOC("$$$/lrc-ai-assistant/PluginInfoDialogSections/replaceSS=Replace ß with ss"),
						}),
					}),
				}),

				f:group_box({
					title = LOC("$$$/LrGeniusAI/UI/PromptTitle=Instructions / Prompt"),
					fill_horizontal = 1,
					f:row({
						f:static_text({
							title = LOC("$$$/lrc-ai-assistant/PluginInfoDialogSections/editPrompts=Template:"),
							width = share("labelWidth"),
						}),
						props.promptTitleMenu,
						f:push_button({
							title = LOC("$$$/lrc-ai-assistant/PluginInfoDialogSections/add=Add"),
							action = function()
								PromptConfigProvider.addPrompt(props)
							end,
						}),
						f:push_button({
							title = LOC("$$$/lrc-ai-assistant/PluginInfoDialogSections/delete=Delete"),
							action = function()
								PromptConfigProvider.deletePrompt(props)
							end,
						}),
					}),
					f:row({
						f:static_text({
							title = LOC("$$$/LrGeniusAI/PromptConfig/PromptField=Custom Prompt:"),
							width = share("labelWidth"),
						}),
						f:scrolled_view({
							height_in_lines = 8,
							fill_horizontal = 1,
							horizontal_scroller = false,
							vertical_scroller = true,
							f:edit_field({
								value = bind("selectedPrompt"),
								width = 430,
								height_in_lines = 20,
								wraps = true,
							}),
						}),
					}),
				}),
			}),

			f:tab_view_item({
				title = "Context",
				identifier = "context",

				-- Section 1: What context to send to the AI
				f:group_box({
					title = LOC("$$$/LrGeniusAI/AnalyzeAndIndex/ContextOptions=AI Context"),
					fill_horizontal = 1,
					f:static_text({
						title = LOC(
							"$$$/LrGeniusAI/AnalyzeAndIndex/ContextHint=Extra information sent alongside photos to improve AI accuracy."
						),
						fill_horizontal = 1,
					}),
					f:spacer({ height = 4 }),
					f:row({
						f:spacer({ width = share("ctxLabelWidth") }),
						f:checkbox({
							value = bind("submitKeywords"),
							title = LOC(
								"$$$/lrc-ai-assistant/PluginInfoDialogSections/submitKeywords=Existing Keywords"
							),
						}),
					}),
					f:row({
						f:spacer({ width = share("ctxLabelWidth") }),
						f:checkbox({
							value = bind("submitFaceNames"),
							title = "People's names from face recognition",
							tooltip = 'Lets the AI write "Ivo and Myriam at the beach" instead of "a couple at the beach". Turn it off to keep the names of the people in your photos on this computer.',
						}),
					}),
					f:row({
						f:spacer({ width = share("ctxLabelWidth") }),
						f:checkbox({
							value = bind("submitFolderName"),
							title = LOC("$$$/lrc-ai-assistant/PluginInfoDialogSections/folderNames=Folder Names"),
						}),
					}),
					f:row({
						f:spacer({ width = share("ctxLabelWidth") }),
						f:checkbox({
							value = bind("submitGps"),
							-- Plain text, not LOC: new strings are written as
							-- finished English (see AGENTS.md).
							title = "Location (from the catalog, the file, or looked up from the GPS coordinates)",
						}),
					}),
					f:separator({ fill_horizontal = 1 }),
					f:row({
						f:static_text({
							title = LOC("$$$/LrGeniusAI/AnalyzeAndIndex/ContextManualLabel=Manual:"),
							width = share("ctxLabelWidth"),
						}),
						f:checkbox({
							value = bind("showPhotoContextDialog"),
							title = LOC(
								"$$$/lrc-ai-assistant/PluginInfoDialogSections/showPhotoContextDialog=Ask for context before each batch"
							),
						}),
					}),
				}),
			}),

			f:tab_view_item({
				title = "Saving",
				identifier = "saving",

				-- Section 2: What to do with the results
				f:group_box({
					title = LOC("$$$/LrGeniusAI/AnalyzeAndIndex/CatalogIntegration=Catalog Integration"),
					fill_horizontal = 1,
					f:row({
						f:static_text({
							title = LOC("$$$/LrGeniusAI/AnalyzeAndIndex/SaveLabel=Save:"),
							width = share("ctxLabelWidth"),
						}),
						f:checkbox({
							value = bind("saveDataToCatalog"),
							title = LOC(
								"$$$/LrGeniusAI/AnalyzeAndIndex/SaveDataToCatalog=Write generated data to Lightroom catalog"
							),
						}),
					}),
					f:separator({ fill_horizontal = 1 }),
					f:row({
						f:static_text({
							title = LOC("$$$/LrGeniusAI/AnalyzeAndIndex/PreSyncLabel=Pre-sync:"),
							width = share("ctxLabelWidth"),
						}),
						f:checkbox({
							value = bind("enableImportBeforeIndex"),
							title = LOC(
								"$$$/LrGeniusAI/AnalyzeAndIndex/EnableImportBeforeIndex=First read titles, captions and keywords from the catalog"
							),
						}),
					}),
				}),

				-- Section 3: How to handle existing data
				f:group_box({
					title = LOC("$$$/LrGeniusAI/AnalyzeAndIndex/DataHandling=Data Handling"),
					fill_horizontal = 1,
					f:row({
						f:static_text({
							title = LOC("$$$/LrGeniusAI/AnalyzeAndIndex/ModeLabel=Mode:"),
							width = share("ctxLabelWidth"),
						}),
						f:radio_button({
							value = bind("regenerateMetadata"),
							title = LOC(
								"$$$/LrGeniusAI/AnalyzeAndIndex/RegenerateMetadata=Create everything again, replacing existing AI data"
							),
							checked_value = true,
						}),
					}),
					f:row({
						f:spacer({ width = share("ctxLabelWidth") }),
						f:radio_button({
							value = bind("regenerateMetadata"),
							title = "Keep existing AI data, only add what is missing (default)",
							checked_value = false,
						}),
					}),
					f:separator({ fill_horizontal = 1 }),
					f:row({
						f:static_text({
							title = LOC("$$$/LrGeniusAI/AnalyzeAndIndex/WriteMode=Write:"),
							width = share("ctxLabelWidth"),
						}),
						f:checkbox({
							value = bind("appendMetadata"),
							title = LOC(
								"$$$/LrGeniusAI/AnalyzeAndIndex/AppendMetadata=Add to existing titles and captions instead of replacing them"
							),
						}),
					}),
				}),
			}),
		}),
	})

	local result = LrDialogs.presentModalDialog({
		title = "Advanced Options",
		contents = contents,
		actionVerb = "OK",
		cancelVerb = "Cancel",
		resizable = true,
	})
	props.promptTitleMenu = nil

	if result ~= "ok" then
		-- In the order of ADVANCED_KEYS: the prompt texts before the choice of
		-- one, because the observers copy between them.
		for _, key in ipairs(ADVANCED_KEYS) do
			props[key] = before[key]
		end
	end
end

---
-- Shows the main configuration dialog for analyze and index task.
-- @param ctx The LrFunctionContext for the dialog.
-- @return table with configuration options or nil if canceled.
--
local function showAnalyzeAndIndexDialog(ctx)
	local f = LrView.osFactory()
	local bind = LrView.bind
	local share = LrView.share

	local props = LrBinding.makePropertyTable(ctx)

	-- Scope settings
	props.scope = prefs.indexScope or "selected"

	-- Check if CLIP model is ready on server
	props.clipReady = SearchIndexAPI.isClipReady() and prefs.useClip
	-- Same "files on disk" question for BioCLIP. No `useX` preference gate:
	-- unlike CLIP, having the species model downloaded *is* the opt-in.
	props.bioclipReady = SearchIndexAPI.isBioclipReady()

	-- Tasks to perform
	props.enableEmbeddings = (prefs.enableEmbeddings ~= false) and props.clipReady -- default true
	props.enableMetadata = prefs.enableMetadata ~= false -- default true
	props.enableFaces = prefs.enableFaces or false
	props.enableSpecies = (prefs.enableSpecies or false) and props.bioclipReady
	props.speciesPrefilter = prefs.speciesPrefilter ~= false -- default true
	props.speciesKeywords = prefs.speciesKeywords or Defaults.speciesKeywords
	props.speciesLinkLang = prefs.speciesLinkLang or Defaults.speciesLinkLang
	props.speciesMinConfidence = prefs.speciesMinConfidence or Defaults.speciesMinConfidence
	props.enableImportBeforeIndex = prefs.enableImportBeforeIndex or false
	props.regenerateMetadata = prefs.regenerateMetadata or false

	-- Metadata generation options
	props.promptTitles = Util.promptMenuItems(prefs.prompts, Defaults.defaultPromptName)

	-- A copy, edited by the dialog and assigned back on OK: LrPrefs saves a key
	-- when it is assigned, not when the table under it changes, and editing the
	-- stored table itself would also keep edits the user cancelled -- in memory
	-- until a restart, or for good once some later save assigned it.
	props.prompts = Util.deepcopy(prefs.prompts)
	-- The stored name can point at a prompt that is no longer there. Resolving
	-- it here is what keeps the picker's value among its items; see
	-- Util.resolvePromptName for what a dangling name does to the dialog.
	props.prompt = Util.resolvePromptName(prefs.prompts, prefs.prompt, Defaults.defaultPromptName)

	props.selectedPrompt = props.prompt and prefs.prompts[props.prompt] or ""

	props:addObserver("prompt", function(properties, key, newValue)
		properties.selectedPrompt = (newValue ~= nil and properties.prompts[newValue]) or ""
	end)

	props:addObserver("selectedPrompt", function(properties, key, newValue)
		Util.storePromptText(properties.prompts, properties.prompt, newValue)
	end)

	props.generateKeywords = prefs.generateKeywords ~= false
	props.generateCaption = prefs.generateCaption ~= false
	props.generateTitle = prefs.generateTitle ~= false
	props.generateAltText = prefs.generateAltText or false
	props.useKeywordHierarchy = prefs.useKeywordHierarchy or false
	props.useCatalogKeywordStructure = prefs.useCatalogKeywordStructure or false
	props.useTopLevelKeyword = prefs.useTopLevelKeyword or false
	props.topLevelKeyword = prefs.topLevelKeyword or "LrGeniusAI"
	props.bilingualKeywords = prefs.bilingualKeywords or false
	props.keywordSecondaryLanguage = prefs.keywordSecondaryLanguage or Defaults.defaultKeywordSecondaryLanguage
	props.keywordAliases = prefs.keywordAliases or false
	props.keywordVocabulary = prefs.keywordVocabulary or Defaults.defaultKeywordVocabulary

	-- AI Model selection (unified across providers)
	props.modelKey = prefs.modelKey -- format: "provider::model"
	props.language = prefs.generateLanguage or "English"
	props.temperature = prefs.temperature or Defaults.defaultTemperature
	props.reasoningEffort = prefs.reasoningEffort or Defaults.defaultReasoningEffort
	props.maxTokens = prefs.maxTokens or Defaults.defaultMaxTokens
	props.replaceSS = prefs.replaceSS or false

	-- The model picker: every provider's models in AiProviders' order. A saved
	-- choice that is not offered right now stays selected, marked as such, so
	-- opening this dialog never quietly moves a run to another provider.
	local modelsResp, modelsErr = SearchIndexAPI.getModels({ includeCloud = true })
	local savedModelKey = AiProviders.resolveSavedKey(modelsResp, prefs.modelKey)
	local modelItems = AiProviders.modelItems(modelsResp, savedModelKey)
	props.modelKey = AiProviders.initialKey(modelItems, savedModelKey)

	-- What Automatic means depends on the model, which is picked on another tab.
	local function refreshVocabularyHint(properties)
		properties.keywordVocabularyHint =
			AiProviders.keywordVocabularyHint(properties.keywordVocabulary, properties.modelKey)
	end
	refreshVocabularyHint(props)
	props:addObserver("modelKey", refreshVocabularyHint)
	props:addObserver("keywordVocabulary", refreshVocabularyHint)
	-- Problems listing a provider the user set up (an Other AI server that
	-- cannot be reached, a rejected key) are shown right under the picker, as
	-- is a backend that did not answer at all.
	local modelWarnings = SearchIndexAPI.condenseMessages(modelsResp and modelsResp.warnings)
	if not modelsResp then
		modelWarnings = "The list of AI models could not be loaded: " .. tostring(modelsErr or "no answer")
	end

	-- Context options
	props.submitKeywords = prefs.submitKeywords or false
	-- Its own switch since #321: whether the names Lightroom put on the faces
	-- may be sent is a different question from how much scenery vocabulary the
	-- model gets, and a name is the one piece of context here that identifies a
	-- person. Init.lua seeds it from submitKeywords so upgrades change nothing.
	props.submitFaceNames = prefs.submitFaceNames ~= false
	props.submitFolderName = prefs.submitFolderName or false
	-- Defaults on: the backend has always read the photo's GPS and put the
	-- place name in the prompt, so switching it off by default would silently
	-- take context away from existing users. The checkbox is what makes it a
	-- choice rather than something that just happens.
	props.submitGps = prefs.submitGps ~= false
	props.showPhotoContextDialog = prefs.showPhotoContextDialog or false

	-- SaveDataToCatalog
	props.saveDataToCatalog = prefs.saveDataToCatalog ~= false -- default true
	props.appendMetadata = prefs.appendMetadata or false

	-- Validation
	props.enableValidation = prefs.enableValidation or false

	-- Custom fields: the sets are edited on a browser page, one is picked here.
	local function loadCustomFieldSets()
		local sets, setsErr = SearchIndexAPI.getCustomFieldSets()
		props.customFieldProblem = setsErr and ("The custom fields could not be loaded: " .. setsErr) or ""
		if not sets then
			return
		end
		props.customFieldItems = CustomFields.menuItems(sets)
		-- A value without an entry leaves the menu blank, so a set that was
		-- deleted on the page turns into "None".
		if not CustomFields.findSet(sets, props.customFieldSet) then
			props.customFieldSet = ""
		end
		props.customFieldsLoaded = true
	end
	props.customFieldSet = prefs.customFieldSet or ""
	props.customFieldItems = CustomFields.menuItems(nil)
	props.customFieldsLoaded = false
	loadCustomFieldSets()

	local function refreshSavingHint(properties)
		properties.savingHint = Util.savingHint(properties)
	end
	refreshSavingHint(props)
	for _, key in ipairs({ "saveDataToCatalog", "regenerateMetadata" }) do
		props:addObserver(key, refreshSavingHint)
	end

	local contents = f:column({
		bind_to_object = props,
		spacing = f:control_spacing(),
		width = 560, -- Fixed width for predictability

		-- Scope Selection
		f:group_box({
			title = LOC("$$$/LrGeniusAI/AnalyzeAndIndex/Scope=Scope"),
			fill_horizontal = 1,
			f:row({
				f:static_text({
					title = LOC("$$$/LrGeniusAI/AnalyzeAndIndex/Scope=Scope:"),
					width = share("labelWidth"),
				}),
				f:popup_menu({
					value = bind("scope"),
					width = 300,
					items = {
						{
							title = LOC("$$$/LrGeniusAI/common/ScopeSelected=Selected photos only"),
							value = "selected",
						},
						{
							title = LOC("$$$/LrGeniusAI/common/ScopeView=Current view"),
							value = "view",
						},
						{
							title = LOC("$$$/LrGeniusAI/AnalyzeAndIndex/ScopeAll=All photos in catalog"),
							value = "all",
						},
						{
							title = LOC("$$$/LrGeniusAI/AnalyzeAndIndex/ScopeMissing=New or unprocessed photos"),
							value = "missing",
						},
					},
				}),
			}),
		}),

		f:group_box({
			title = "What to do",
			fill_horizontal = 1,
			f:row({
				f:checkbox({
					value = bind("enableMetadata"),
					title = "Let the AI write:",
				}),
			}),
			f:row({
				f:spacer({ width = 20 }),
				f:checkbox({
					value = bind("generateKeywords"),
					enabled = bind("enableMetadata"),
					title = LOC("$$$/lrc-ai-assistant/PluginInfoDialogSections/keywords=Keywords"),
				}),
				f:spacer({ width = 10 }),
				f:checkbox({
					value = bind("generateTitle"),
					enabled = bind("enableMetadata"),
					title = LOC("$$$/lrc-ai-assistant/PluginInfoDialogSections/title=Title"),
				}),
				f:spacer({ width = 10 }),
				f:checkbox({
					value = bind("generateCaption"),
					enabled = bind("enableMetadata"),
					title = LOC("$$$/lrc-ai-assistant/PluginInfoDialogSections/caption=Caption"),
				}),
				f:spacer({ width = 10 }),
				f:checkbox({
					value = bind("generateAltText"),
					enabled = bind("enableMetadata"),
					title = LOC("$$$/lrc-ai-assistant/PluginInfoDialogSections/alttext=Alt Text"),
				}),
			}),
			f:row({
				f:checkbox({
					value = bind("enableEmbeddings"),
					title = LOC("$$$/LrGeniusAI/AnalyzeAndIndex/EnableEmbeddings=Enable smart photo search"),
					enabled = props.clipReady,
				}),
				f:static_text({
					title = LOC(
						"$$$/LrGeniusAI/AnalyzeAndIndex/ClipNotReady=(The AI search model is missing. Download it in the Plug-in Manager)"
					),
					text_color = LrColor(1, 0, 0),
					visible = not props.clipReady,
					size = "small",
				}),
			}),
			f:row({
				f:checkbox({
					value = bind("enableFaces"),
					title = LOC("$$$/LrGeniusAI/AnalyzeAndIndex/EnableFaces=Enable face detection"),
				}),
			}),
			f:row({
				f:checkbox({
					value = bind("enableSpecies"),
					title = LOC("$$$/LrGeniusAI/AnalyzeAndIndex/EnableSpecies=Identify animal and plant species"),
					enabled = props.bioclipReady,
				}),
				f:static_text({
					title = LOC(
						"$$$/LrGeniusAI/AnalyzeAndIndex/BioclipNotReady=(Species model is missing. Please download it in the Plugin Manager)"
					),
					text_color = LrColor(1, 0, 0),
					visible = not props.bioclipReady,
					size = "small",
				}),
			}),
		}),

		f:group_box({
			title = "AI",
			fill_horizontal = 1,
			f:row({
				f:static_text({
					title = LOC("$$$/lrc-ai-assistant/PluginInfoDialogSections/aiModel=AI Model:"),
					width = share("labelWidth"),
				}),
				f:column({
					f:popup_menu({
						value = bind("modelKey"),
						items = modelItems,
						width = 300,
					}),
					-- Only there when there is something to say; an
					-- empty text would still take up its row.
					modelWarnings and f:static_text({
						title = modelWarnings,
						text_color = LrColor(0.8, 0, 0),
						size = "small",
						wrap = true,
						width = 300,
					}) or nil,
				}),
			}),
			f:row({
				f:static_text({
					title = LOC("$$$/lrc-ai-assistant/PluginInfoDialogSections/generateLanguage=Language:"),
					width = share("labelWidth"),
				}),
				f:combo_box({
					value = bind("language"),
					immediate = true,
					items = Defaults.generateLanguages,
				}),
			}),
		}),

		f:row({
			f:checkbox({
				enabled = bind("saveDataToCatalog"),
				value = bind("enableValidation"),
				title = "Let me review each photo before saving",
			}),
		}),
		-- Both settings behind it are in the Advanced dialog and are remembered, so
		-- say here what this run will do with texts that are already there.
		f:static_text({
			title = bind("savingHint"),
			size = "small",
			width = 540,
		}),
		f:row({
			f:push_button({
				title = "Advanced options...",
				action = function()
					showAdvancedOptionsDialog(props, loadCustomFieldSets)
				end,
			}),
		}),
	})

	local result = LrDialogs.presentModalDialog({
		title = "Tag & Describe Photos",
		contents = contents,
		actionVerb = LOC("$$$/LrGeniusAI/common/Start=Start"),
		cancelVerb = LOC("$$$/LrGeniusAI/common/Cancel=Cancel"),
		resizable = true,
	})

	if result == "ok" then
		-- Save preferences
		prefs.indexScope = props.scope
		prefs.enableEmbeddings = props.enableEmbeddings
		prefs.enableMetadata = props.enableMetadata
		prefs.enableFaces = props.enableFaces
		prefs.enableSpecies = props.enableSpecies
		prefs.speciesPrefilter = props.speciesPrefilter
		prefs.speciesKeywords = props.speciesKeywords
		prefs.speciesLinkLang = props.speciesLinkLang
		prefs.enableImportBeforeIndex = props.enableImportBeforeIndex
		prefs.regenerateMetadata = props.regenerateMetadata
		prefs.appendMetadata = props.appendMetadata
		prefs.generateKeywords = props.generateKeywords
		prefs.generateCaption = props.generateCaption
		prefs.generateTitle = props.generateTitle
		prefs.generateAltText = props.generateAltText
		if props.customFieldsLoaded then
			prefs.customFieldSet = props.customFieldSet
		end
		-- Persist selected model key and provider for backwards compatibility
		prefs.modelKey = props.modelKey
		local chosenProvider = AiProviders.splitModelKey(props.modelKey)
		if chosenProvider then
			prefs.ai = chosenProvider
		end
		-- Checked here, against the list the picker showed, and reported by the
		-- run before any photo is exported.
		props.modelUnavailableReason = AiProviders.unavailableReason(modelsResp, props.modelKey)
		prefs.generateLanguage = props.language
		prefs.temperature = props.temperature
		prefs.reasoningEffort = props.reasoningEffort
		prefs.maxTokens = props.maxTokens
		prefs.submitKeywords = props.submitKeywords
		prefs.submitFaceNames = props.submitFaceNames
		prefs.submitFolderName = props.submitFolderName
		prefs.submitGps = props.submitGps
		prefs.showPhotoContextDialog = props.showPhotoContextDialog
		prefs.enableValidation = props.enableValidation
		prefs.saveDataToCatalog = props.saveDataToCatalog
		prefs.replaceSS = props.replaceSS
		prefs.prompts = props.prompts
		prefs.prompt = Util.resolvePromptName(props.prompts, props.prompt, Defaults.defaultPromptName)
		prefs.useKeywordHierarchy = props.useKeywordHierarchy
		prefs.useCatalogKeywordStructure = props.useCatalogKeywordStructure
		prefs.useTopLevelKeyword = props.useTopLevelKeyword
		prefs.topLevelKeyword = props.topLevelKeyword
		if props.useTopLevelKeyword then
			prefs.topLevelKeywordHistory =
				Util.pushHistory(prefs.topLevelKeywordHistory, props.topLevelKeyword, Defaults.inputHistoryLength)
		end
		prefs.bilingualKeywords = props.bilingualKeywords
		prefs.keywordSecondaryLanguage = props.keywordSecondaryLanguage
		prefs.keywordAliases = props.keywordAliases
		prefs.keywordVocabulary = props.keywordVocabulary

		-- Keep track of used top-level keywords
		if props.useTopLevelKeyword then
			Util.appendToPrefsList(prefs, "knownTopLevelKeywords", props.topLevelKeyword)
		end

		return props
	end

	return nil
end

local function showPhotoContextDialog(photo)
	local f = LrView.osFactory()
	local bind = LrView.bind

	local props = {}
	props.skipFromHere = SkipPhotoContextDialog
	local photoContextFromCatalog = photo:getPropertyForPlugin(_PLUGIN, "photoContext")
	if photoContextFromCatalog ~= nil then
		PhotoContextData = photoContextFromCatalog
	end
	props.photoContextData = PhotoContextData
	props.skipFromHere = false

	local dialogView = f:column({
		bind_to_object = props,
		f:row({
			f:static_text({
				title = photo:getFormattedMetadata("fileName"),
			}),
		}),
		f:row({
			f:spacer({
				height = 10,
			}),
		}),
		f:row({
			alignment = "center",
			f:catalog_photo({
				photo = photo,
				width = 300,
			}),
		}),
		f:row({
			f:spacer({
				height = 10,
			}),
		}),
		f:row({
			f:static_text({
				title = LOC("$$$/lrc-ai-assistant/AnalyzeImageTask/PhotoContextDialogData=Photo Context"),
			}),
		}),
		f:row({
			f:spacer({
				height = 10,
			}),
		}),
		f:row({
			f:edit_field({
				value = bind("photoContextData"),
				width_in_chars = 40,
				height_in_lines = 10,
			}),
		}),
		f:row({
			f:spacer({
				height = 10,
			}),
		}),
		f:checkbox({
			value = bind("skipFromHere"),
			title = LOC("$$$/lrc-ai-assistant/AnalyzeImageTask/SkipPreflightFromHere=Use for all following pictures."),
		}),
	})

	local result = LrDialogs.presentModalDialog({
		title = LOC("$$$/lrc-ai-assistant/AnalyzeImageTask/PhotoContextDialogData=Photo Context"),
		contents = dialogView,
	})

	SkipPhotoContextDialog = props.skipFromHere

	return result, props.photoContextData, props.skipFromHere
end

LrTasks.startAsyncTask(function()
	LrFunctionContext.callWithContext("AnalyzeAndIndexTask", function(context)
		LrDialogs.attachErrorDialogToFunctionContext(context)
		-- Check server connection
		if not Util.waitForServerDialog() then
			return
		end

		-- Show dialog
		local props = showAnalyzeAndIndexDialog(context)
		if not props then
			return
		end

		-- Validate that at least one task is selected.
		--
		-- `enableSpecies` counts: identifying species is a complete run on its
		-- own, and the save pass below covers exactly that case (species on,
		-- metadata off). Leaving it out of this list is what made a
		-- species-only run refuse to start.
		if
			not props.enableEmbeddings
			and not props.enableMetadata
			and not props.enableFaces
			and not props.enableSpecies
		then
			LrDialogs.showError(
				LOC("$$$/LrGeniusAI/AnalyzeAndIndex/NoTasksSelected=Please select at least one task to perform.")
			)
			return
		end

		-- Warn when "New or unprocessed photos" scope is combined with "Create everything again":
		-- the backend will treat every photo as needing processing, so delta filtering has no effect.
		if props.scope == "missing" and props.regenerateMetadata then
			local confirm = LrDialogs.confirm(
				LOC("$$$/LrGeniusAI/AnalyzeAndIndex/RegenerateWithDeltaTitle=Scope conflict"),
				LOC(
					'$$$/LrGeniusAI/AnalyzeAndIndex/RegenerateWithDeltaMessage=You selected "New or unprocessed photos" but "Create everything again" is also on (Advanced options > Saving). All photos will be processed — the delta filter has no effect. Continue?'
				),
				LOC("$$$/LrGeniusAI/common/Continue=Continue"),
				LOC("$$$/LrGeniusAI/common/Cancel=Cancel")
			)
			if confirm ~= "ok" then
				return
			end
		end

		-- Read again here, so what was changed on the page while the dialog was
		-- open counts. The question is part of what the user asked for, so a
		-- run without it does not start.
		local customFields = {}
		if props.enableMetadata and props.customFieldsLoaded and props.customFieldSet ~= "" then
			local sets, setsErr = SearchIndexAPI.getCustomFieldSets()
			if not sets then
				ErrorHandler.handleError("The custom fields could not be loaded", setsErr)
				return
			end
			local set = CustomFields.findSet(sets, props.customFieldSet)
			customFields = set and set.fields or {}
			if #customFields == 0 then
				LrDialogs.showError(
					"The selected set of custom fields is empty or was deleted. Choose another one, or none, "
						.. "and start again."
				)
				return
			end
		end

		-- Build tasks array
		local tasks = {}
		if props.enableEmbeddings then
			table.insert(tasks, "embeddings")
		end
		if props.enableMetadata then
			table.insert(tasks, "metadata")
		end
		if props.enableFaces then
			table.insert(tasks, "faces")
		end
		if props.enableSpecies then
			table.insert(tasks, "species")
		end

		-- Asked here, before a single photo is exported: an on-device model
		-- that is not downloaded yet does not fail the run, it silently drops
		-- whatever it was for, and finding that out from the completion dialog
		-- means the whole indexing time has already been spent.
		if not SearchIndexAPI.confirmModelsReadyForTasks(tasks) then
			return
		end

		-- Parse provider and model from unified modelKey (format: provider::model)
		local providerFromKey, modelFromKey = AiProviders.splitModelKey(props.modelKey)

		-- The language model only matters for metadata; embeddings, faces and
		-- species run without one.
		local connection = {}
		if props.enableMetadata then
			if props.modelUnavailableReason then
				LrDialogs.showError(props.modelUnavailableReason)
				return
			end
			local connectionErr
			connection, connectionErr = AiProviders.connectionOptions(providerFromKey, Secrets.connectionFields(prefs))
			if not connection then
				LrDialogs.showError(connectionErr)
				return
			end
		end

		-- Build options for the API
		local options = {
			tasks = tasks,
			provider = providerFromKey,
			model = modelFromKey,
			language = props.language,
			temperature = props.temperature,
			reasoning_effort = props.reasoningEffort,
			max_tokens = props.maxTokens,
			generate_keywords = props.generateKeywords,
			generate_caption = props.generateCaption,
			generate_title = props.generateTitle,
			generate_alt_text = props.generateAltText,
			submit_keywords = props.submitKeywords,
			submit_face_tags = props.submitFaceNames,
			submit_folder_names = props.submitFolderName,
			submit_gps = props.submitGps,
			submit_user_context = props.showPhotoContextDialog,
			enableMetadata = props.enableMetadata,
			enableFaces = props.enableFaces,
			species_prefilter = props.speciesPrefilter,
			species_min_confidence = props.speciesMinConfidence,
			replace_ss = props.replaceSS,
			regenerate_metadata = props.regenerateMetadata,
			-- Blank means "no persona of my own"; absent is how the backend is
			-- told to use its own default.
			prompt = Util.promptForRequest(props.selectedPrompt),
			bilingual_keywords = props.bilingualKeywords,
			keyword_secondary_language = props.keywordSecondaryLanguage,
			generate_aliases = props.keywordAliases,
			-- Tells the backend which requests belong together: a virtual copy
			-- shares its master's index entry, so one run can meet it twice.
			run_id = string.format("%.3f", LrDate.currentTime()),
		}
		if #customFields > 0 then
			options.custom_fields = customFields
		end
		-- The key and server address the chosen provider needs, if any.
		options.api_key = connection.api_key
		options.server_url = connection.server_url

		if prefs.useKeywordHierarchy then
			if prefs.useCatalogKeywordStructure then
				options.keyword_categories = MetadataManager.getCatalogKeywordHierarchy()
			else
				options.keyword_categories = KeywordConfigProvider.getKeywordCategories()
			end
		end

		-- Create progress scope
		local progressScope = LrProgressScope({
			title = LOC("$$$/LrGeniusAI/AnalyzeAndIndex/ProgressTitle=Processing photos..."),
			functionContext = context,
		})

		-- Give the model the vocabulary it already has, so it reuses existing
		-- terms instead of inventing near-synonyms with different casing — unless
		-- the Catalog vocabulary setting leaves it out for this model. Counting
		-- keyword usage walks the whole keyword tree, so it runs under the progress
		-- scope rather than silently freezing the UI on a large catalog.
		if
			props.generateKeywords
			and props.enableMetadata
			and AiProviders.sendsKeywordVocabulary(props.keywordVocabulary, props.modelKey)
		then
			progressScope:setCaption(
				LOC("$$$/LrGeniusAI/AnalyzeAndIndex/ReadingCatalogKeywords=Reading catalog keywords...")
			)
			options.catalog_keywords =
				MetadataManager.collectCatalogKeywordNames(Defaults.catalogKeywordLimit, options.keyword_categories)
		end

		-- Get photos to process
		-- For scope 'missing', pass task options so backend checks which photos need the selected tasks
		-- A run that keeps existing data can also fill the text fields that are
		-- still empty on photos that have some text. `gapFields` is empty when
		-- there is nothing of the kind to look for.
		local textFields = props.enableMetadata and TextGaps.requested(options) or {}
		local gapFields = props.regenerateMetadata and {} or textFields
		local taskOptionsForScope = (props.scope == "missing")
				and {
					enableEmbeddings = props.enableEmbeddings,
					enableMetadata = props.enableMetadata,
					enableFaces = props.enableFaces,
					enableSpecies = props.enableSpecies,
					regenerateMetadata = props.regenerateMetadata,
					textFields = gapFields,
					customFields = customFields,
					wantsText = #textFields > 0,
					importFirst = props.enableImportBeforeIndex,
				}
			or nil

		-- Use the main progress scope for "missing" lookup so the bar resets for import/analysis (nested child scopes complete the parent segment).
		local lookupScope = (props.scope == "missing") and progressScope or nil
		local photosToProcess, errorStatus, partialText =
			PhotoSelector.getPhotosInScope(props.scope, taskOptionsForScope, lookupScope)

		local runWarnings = {}
		local hasSelection = type(photosToProcess) == "table" and #photosToProcess > 0
		if props.scope ~= "missing" and hasSelection and #gapFields > 0 then
			progressScope:setCaption("Looking for photos with only some text...")
			local function isCanceled()
				return progressScope:isCanceled()
			end
			local gaps, noText
			local photoIds, gapErr = SearchIndexAPI.getPhotoIdsForPhotos(photosToProcess, { isCanceled = isCanceled })
			if photoIds then
				gaps, gapErr, noText = TextGaps.find(photosToProcess, photoIds, gapFields, {
					importFirst = props.enableImportBeforeIndex,
					isCanceled = isCanceled,
				})
			end
			if gapErr == "canceled" then
				progressScope:done()
				return
			elseif gaps then
				partialText = { gaps = gaps, photos = photosToProcess, noText = noText }
			else
				-- The run itself does not depend on this.
				table.insert(
					runWarnings,
					"Photos that have only some of the selected text were left as they are, because they could not be looked up: "
						.. tostring(gapErr)
				)
			end
		end

		-- Asked before anything is sent: each of these photos costs a request
		-- to the model, which an ordinary run would not have made.
		if partialText and #partialText.gaps > 0 then
			local answer = TextGaps.ask(partialText.gaps)
			if answer == "cancel" then
				progressScope:done()
				return
			elseif answer == "fill" then
				photosToProcess = partialText.photos
				options.fill_missing_fields = true
			end
		end

		if photosToProcess == nil or type(photosToProcess) ~= "table" or #photosToProcess == 0 then
			progressScope:done()
			if errorStatus == "Invalid view" then
				LrDialogs.message(
					LOC("$$$/LrGeniusAI/common/InvalidViewTitle=Invalid View"),
					LOC(
						"$$$/LrGeniusAI/common/InvalidViewMessage=The 'Current view' scope only works when a folder or collection is selected."
					),
					"info"
				)
			else
				log:info(
					"No photos found to process in scope: " .. props.scope .. " errorStatus: " .. (errorStatus or "nil")
				)
				LrDialogs.message(
					LOC("$$$/LrGeniusAI/common/NoPhotosTitle=No Photos Found"),
					LOC("$$$/LrGeniusAI/common/NoPhotosInScope=No photos found in the selected scope."),
					"info"
				)
			end
			return
		end

		-- Per-photo progress for import and analysis (denominator = photos to process, not 1)
		progressScope:setCaption(
			LOC("$$$/LrGeniusAI/AnalyzeAndIndex/ProgressCount=^1 photos to process", tostring(#photosToProcess))
		)
		progressScope:setPortionComplete(0, #photosToProcess)

		-- If photo context dialog is enabled, show it for each photo
		local contextNotSaved = 0
		if props.showPhotoContextDialog and props.enableMetadata then
			-- Show photo context dialog to gather additional context
			local skipFromHere = false
			local contextData = ""
			for _, photo in ipairs(photosToProcess) do
				local result
				if not skipFromHere then
					result, contextData, skipFromHere = showPhotoContextDialog(photo)
					if result == "cancel" then
						log:trace(
							"User canceled photo context dialog for photo: "
								.. (photo:getFormattedMetadata("fileName") or "unknown")
						)
						progressScope:done()
						LrDialogs.message(
							LOC("$$$/LrGeniusAI/common/TaskCanceled/Title=Task Canceled"),
							LOC("$$$/LrGeniusAI/common/TaskCanceled/Message=The task was canceled by the user."),
							"info"
						)
						return
					end
				end
				local saved, saveErr = Util.privateCatalogWrite(LrApplication.activeCatalog(), function()
					photo:setPropertyForPlugin(_PLUGIN, "photoContext", contextData)
				end)
				if not saved then
					contextNotSaved = contextNotSaved + 1
					log:error("Could not save the photo context: " .. tostring(saveErr))
				end
			end
		end

		if contextNotSaved > 0 then
			table.insert(
				runWarnings,
				"The photo context you entered could not be saved for "
					.. tostring(contextNotSaved)
					.. " photo(s) because Lightroom was busy writing to the catalog, so their captions and keywords "
					.. "were generated without it. Run them again to use the context."
			)
		end

		if props.enableImportBeforeIndex then
			log:trace("Importing existing metadata from catalog before indexing...")
			local _, importProcessed, importFailed, importErrors =
				SearchIndexAPI.importMetadataFromCatalog(photosToProcess, progressScope, false)
			if importFailed and importFailed > 0 then
				table.insert(
					runWarnings,
					"Before indexing, metadata could not be imported for "
						.. tostring(importFailed)
						.. " of "
						.. tostring(importProcessed)
						.. " selected photo(s); those photos were analyzed without the catalog keywords and captions they already have."
						.. (importErrors and (" " .. importErrors) or "")
				)
			end
		end

		local runStartedAt = LrDate.currentTime()
		log:info(
			"Tag & Describe started: "
				.. tostring(#photosToProcess)
				.. " photo(s), scope="
				.. tostring(props.scope)
				.. ", tasks="
				.. table.concat(options.tasks or {}, "+")
				.. (props.enableMetadata and (", model=" .. tostring(options.provider) .. "/" .. tostring(options.model)) or "")
				.. ", originals="
				.. tostring(prefs.indexSubmitOriginals == true)
				.. ", regenerate="
				.. tostring(props.regenerateMetadata == true)
		)

		-- Shared across every applyMetadata call of this run: the keyword lookup cache and
		-- the alias-dedup index are both O(catalog keywords) to build, so they must not be
		-- rebuilt per photo. Also lets keywords resolved for earlier photos dedupe later ones.
		local keywordSessionCache = {}

		-- Keyword writes report their failures back instead of only logging
		-- them; collect them for the completion dialog.
		local metadataWarnings = {}
		local function collectMetadataWarnings(returned)
			for _, warning in ipairs(returned or {}) do
				table.insert(metadataWarnings, warning)
			end
		end

		local customFieldOptions = {
			fields = customFields,
			runId = options.run_id,
			useTopLevelKeyword = props.useTopLevelKeyword,
			topLevelKeyword = props.topLevelKeyword,
			keywordSessionCache = keywordSessionCache,
		}

		-- Before the index reads the photo's keywords back from the catalog,
		-- so it learns these as well.
		local function saveCustomFields(photo, response)
			if #customFields > 0 and response then
				collectMetadataWarnings(
					MetadataManager.applyCustomFields(photo, response.custom_fields, customFieldOptions)
				)
			end
		end

		local function customFieldPlan(photo, response)
			if #customFields == 0 or type(response.custom_fields) ~= "table" then
				return {}
			end
			return (MetadataManager.planCustomFields(photo, response.custom_fields, customFieldOptions))
		end

		-- What may be written to a photo, and how. A run that keeps existing
		-- data leaves alone what Lightroom already has (TextGaps.writable); the
		-- second value says whether that leaves anything to write.
		local function applyOptions(photo, response)
			local hadText = partialText ~= nil and not partialText.noText[response.photo_id]
			local writable, any = TextGaps.writable(photo, response, textFields, props.regenerateMetadata, hadText)
			return {
				applyKeywords = writable.keywords,
				applyTitle = writable.title,
				applyCaption = writable.caption,
				applyAltText = writable.alt_text,
				useTopLevelKeyword = props.useTopLevelKeyword,
				topLevelKeyword = props.topLevelKeyword,
				generateAliases = props.keywordAliases,
				appendMetadata = props.appendMetadata,
				keywordSessionCache = keywordSessionCache,
			},
				any
		end

		-- Writes one photo's species identification, when the run asked for
		-- one. A function rather than an inline block because the call now
		-- happens at three different points: the review path can only make it
		-- once the dialog has said whether the results were kept (#327), and
		-- the two paths without a dialog make it straight away.
		--
		-- `props.enableSpecies` gates all three. The inline path used to write
		-- whatever species the backend had on file even on a run with species
		-- switched off, which could add species keywords nobody asked for;
		-- backfilling old identifications is what "Retrieve metadata" is for.
		local function saveSpecies(photo, response)
			if props.enableSpecies and response and response.species then
				collectMetadataWarnings(MetadataManager.applySpecies(photo, response.species, {
					applySpeciesKeywords = props.speciesKeywords,
					keywordSessionCache = keywordSessionCache,
				}))
			end
		end

		-- Three places read a photo's data back after the run: the inline apply
		-- below, the species pass and the save pass. getPhotoData hands each of
		-- them nil twice over — once when the request failed and once when the
		-- index has nothing for the photo — so the two are counted apart instead
		-- of becoming one silent shortfall.
		local photoDataErrCount = 0
		local photoDataMissingCount = 0

		-- When validation is disabled, apply metadata inline as each photo's analysis returns
		-- so keywords/title/caption land on photos progressively instead of all at the end.
		-- Validation-on keeps the two-phase flow because modal dialogs must serialize on the main task.
		local usedInlineApply = false
		if props.enableMetadata and props.saveDataToCatalog and not props.enableValidation then
			usedInlineApply = true
			options.onPhotoAnalyzed = function(photo, photoId, scope)
				local response, photoDataErr = SearchIndexAPI.getPhotoData(photoId)
				if photoDataErr then
					photoDataErrCount = photoDataErrCount + 1
				elseif not response then
					photoDataMissingCount = photoDataMissingCount + 1
				end
				saveSpecies(photo, response)
				if response and response.metadata then
					collectMetadataWarnings(
						MetadataManager.applyMetadata(photo, response, nil, applyOptions(photo, response))
					)
					saveCustomFields(photo, response)
					local impFailed =
						select(3, SearchIndexAPI.importMetadataFromCatalog({ photo }, scope, false, false))
					if impFailed and impFailed > 0 then
						table.insert(
							runWarnings,
							"After applying metadata, the search index could not be updated for "
								.. tostring(impFailed)
								.. " photo(s). Re-run indexing to fix this."
						)
					end
				end
			end
		end

		local status, processed, failed, processedPhotos, combinedError, combinedWarnings
		status, processed, failed, processedPhotos, combinedError, combinedWarnings =
			SearchIndexAPI.analyzeAndIndexSelectedPhotos(photosToProcess, progressScope, options, false)

		-- Species results have their own save pass for the one case the metadata
		-- paths cannot cover: a run with "Identify species" ticked but metadata
		-- off would index the photos and then write nothing to the catalog,
		-- because every other save path here is gated on `enableMetadata`. When
		-- metadata *is* on, species rides along on that path's /get instead
		-- (inline callback above, or the two-phase loop below).
		if
			status ~= "allfailed"
			and props.enableSpecies
			and props.saveDataToCatalog
			and not usedInlineApply
			and not props.enableMetadata
		then
			log:trace("Saving species identifications for processed photos...")
			local speciesCount = 0
			for _, photo in ipairs(processedPhotos) do
				local photoId = SearchIndexAPI.getPhotoIdForPhoto(photo)
				if photoId then
					local response, photoDataErr = SearchIndexAPI.getPhotoData(photoId)
					if photoDataErr then
						photoDataErrCount = photoDataErrCount + 1
					elseif not response then
						photoDataMissingCount = photoDataMissingCount + 1
					end
					if response and response.species then
						saveSpecies(photo, response)
						speciesCount = speciesCount + 1
					end
				end
			end
			log:trace("Saved species data for " .. speciesCount .. " photo(s)")
		end

		-- Aesthetic score and genre are computed by the "smart search" task and
		-- are not text anyone reviews, so they have a pass of their own rather
		-- than riding on the metadata paths below (which only run with
		-- metadata generation on). Read back one photo at a time like the
		-- species pass; a backend that has neither simply returns no block.
		if status ~= "allfailed" and props.enableEmbeddings and props.saveDataToCatalog then
			log:trace("Saving aesthetic scores for processed photos...")
			local aestheticCount = 0
			for _, photo in ipairs(processedPhotos) do
				local photoId = SearchIndexAPI.getPhotoIdForPhoto(photo)
				if photoId then
					local response, photoDataErr = SearchIndexAPI.getPhotoData(photoId)
					if photoDataErr then
						photoDataErrCount = photoDataErrCount + 1
					elseif not response then
						photoDataMissingCount = photoDataMissingCount + 1
					else
						local written, aestheticWarning = MetadataManager.applyAesthetic(photo, response.aesthetic)
						if written then
							aestheticCount = aestheticCount + 1
						elseif aestheticWarning then
							collectMetadataWarnings({ aestheticWarning })
						end
					end
				end
			end
			log:trace("Saved aesthetic data for " .. aestheticCount .. " photo(s)")
		end

		-- Set when the review dialog stops the save pass below: photos already
		-- written stay written, the rest were never looked at. The run still
		-- ends with the backend's status, so this has to be said separately.
		local reviewCanceledAt = nil

		-- Declared out here, next to it, so the completion dialogs below can
		-- read them. The backend's own figures never see a photo the review
		-- discarded or one with no photo ID to write to, so a run made up
		-- largely of those ended looking like a clean one (#396).
		local savedCount = 0
		local discardedCount = 0
		local noPhotoIdCount = 0
		local unchangedCount = 0
		local metadataSavePassRan = false

		if status ~= "allfailed" and props.enableMetadata and props.saveDataToCatalog and not usedInlineApply then
			log:trace("Saving metadata for processed photos...")
			metadataSavePassRan = true

			local skipFromHere = false

			for photoIndex, photo in ipairs(processedPhotos) do
				-- Process responses if validation is enabled or just save metadata
				local photoId, photoIdErr = SearchIndexAPI.getPhotoIdForPhoto(photo)
				if photoId then
					local response, photoDataErr = SearchIndexAPI.getPhotoData(photoId)
					if photoDataErr then
						photoDataErrCount = photoDataErrCount + 1
					elseif not response then
						photoDataMissingCount = photoDataMissingCount + 1
					end

					-- Written at the end of this iteration rather than here, so
					-- it shares the loop's one /get per photo without being
					-- written before the user has said what to do with the
					-- photo's results. The review dialog shows the
					-- identification read-only — a taxonomic call is not free
					-- text to reword — but Discard has to discard it along
					-- with everything else, and Cancel has to write nothing
					-- at all (#327).
					local writeSpecies = true

					log:trace("Got generated data for photo: " .. (photo:getFormattedMetadata("fileName") or "unknown"))

					local hasMetadata = props.enableMetadata and response and response.metadata
					local nothingToReview = false
					if hasMetadata and not (props.enableSpecies and response.species) then
						nothingToReview = not select(2, applyOptions(photo, response))
							and not CustomFields.hasChanges(customFieldPlan(photo, response))
					end

					if nothingToReview then
						-- Nothing was generated for the photo, and Lightroom has
						-- all the text the index has. No review of text that
						-- would not be written either way.
						unchangedCount = unchangedCount + 1
					elseif props.enableValidation and hasMetadata then
						local result, validatedData

						if not skipFromHere then
							-- Show validation dialog
							local reviewOptions = applyOptions(photo, response)
							reviewOptions.customFieldLines = CustomFields.lines(customFieldPlan(photo, response))
							result, validatedData =
								MetadataManager.showValidationDialog(context, photo, response, reviewOptions)

							if validatedData ~= nil and validatedData.skipFromHere then
								log:trace("Skipping validation from here for subsequent photos.")
								skipFromHere = true
							end

							writeSpecies = result == "ok" and validatedData ~= nil and validatedData.saveSpecies == true

							if result == "ok" and validatedData then
								-- Apply validated metadata
								collectMetadataWarnings(
									MetadataManager.applyMetadata(
										photo,
										response,
										validatedData,
										applyOptions(photo, response)
									)
								)

								if validatedData.saveCustomFields then
									saveCustomFields(photo, response)
								elseif #reviewOptions.customFieldLines > 0 then
									-- Turned down: the index forgets them too, or
									-- the next run would take them as answered.
									SearchIndexAPI.removePhotoMetadata(photoId, { "custom_fields" })
								end

								-- Overwrite with validated data
								log:trace(
									"Reimported validated metadata for photo: "
										.. (photo:getFormattedMetadata("fileName") or "unknown")
								)
								local impFailed =
									select(3, SearchIndexAPI.importMetadataFromCatalog({ photo }, progressScope, false))
								if impFailed and impFailed > 0 then
									table.insert(
										runWarnings,
										"After applying metadata, the search index could not be updated for "
											.. tostring(impFailed)
											.. " photo(s). Re-run indexing to fix this."
									)
								end

								savedCount = savedCount + 1
							elseif result == "other" then
								discardedCount = discardedCount + 1
								-- Clear only metadata so the photo stays in the index and can be regenerated later.
								-- Text the photo had before this run stays too.
								SearchIndexAPI.removePhotoMetadata(
									photoId,
									TextGaps.discarded(
										response,
										props.regenerateMetadata,
										props.enableSpecies,
										#customFields > 0
									)
								)
								local rejected, rejectErr = Util.addPhotoToRejectedDescriptionsCollection(
									photo,
									Defaults.catalogWriteAccessOptions
								)
								if not rejected then
									table.insert(
										runWarnings,
										(photo:getFormattedMetadata("fileName") or "A discarded photo")
											.. ' was not added to "Rejected AI Descriptions": '
											.. tostring(rejectErr)
											.. ". Add it to the collection by hand if you want to find it there."
									)
								end
							elseif result == "cancel" then
								-- Cancel during the review stops the save pass
								-- from here on (#375); the remaining photos are
								-- reported after the loop, not just logged.
								reviewCanceledAt = photoIndex
								break
							end
						else
							-- Validation has been skipped from here on; apply metadata without showing dialog
							collectMetadataWarnings(
								MetadataManager.applyMetadata(photo, response, nil, applyOptions(photo, response))
							)
							saveCustomFields(photo, response)

							log:trace(
								"Applied metadata without validation for photo (skipFromHere active): "
									.. (photo:getFormattedMetadata("fileName") or "unknown")
							)
							local impFailed =
								select(3, SearchIndexAPI.importMetadataFromCatalog({ photo }, progressScope, false))
							if impFailed and impFailed > 0 then
								table.insert(
									runWarnings,
									"After applying metadata, the search index could not be updated for "
										.. tostring(impFailed)
										.. " photo(s). Re-run indexing to fix this."
								)
							end

							savedCount = savedCount + 1
						end
					elseif hasMetadata then
						-- Directly save generated metadata without validation
						collectMetadataWarnings(
							MetadataManager.applyMetadata(photo, response, nil, applyOptions(photo, response))
						)
						saveCustomFields(photo, response)
						savedCount = savedCount + 1
					end

					-- The deferred write from the top of the loop. Unreachable
					-- on Cancel, which breaks out above — that is the point.
					if writeSpecies then
						saveSpecies(photo, response)
					end
				else
					log:error("Skipping photo data retrieval due to missing photo_id: " .. tostring(photoIdErr))
					noPhotoIdCount = noPhotoIdCount + 1
				end
			end
		end

		-- Read back here, after the last of the three sites above. The two nil
		-- cases stay separate in the report: one is a request that never made
		-- it to the backend, the other a photo the index has nothing for.
		if photoDataErrCount > 0 then
			table.insert(
				runWarnings,
				"The search index could not be read for "
					.. tostring(photoDataErrCount)
					.. " photo(s), so nothing was applied to them."
			)
		end
		if photoDataMissingCount > 0 then
			table.insert(
				runWarnings,
				"The search index holds no data for "
					.. tostring(photoDataMissingCount)
					.. " photo(s), so nothing was written for them."
			)
		end

		progressScope:done()

		-- Every warning of the run, whatever the outcome: the backend's (per
		-- photo), the run's own, and failed keyword writes. The success and
		-- partial-failure summaries each used to drop a different one of these.
		local function collectWarnings()
			local parts = {}
			-- A numeric loop, not ipairs: any of the three may be nil.
			local sources = {
				combinedWarnings,
				SearchIndexAPI.condenseMessages(runWarnings),
				SearchIndexAPI.condenseMessages(metadataWarnings),
			}
			for i = 1, 3 do
				if not Util.nilOrEmpty(sources[i]) then
					table.insert(parts, sources[i])
				end
			end
			return #parts > 0 and table.concat(parts, "\n") or nil
		end

		-- Say how much the review cancel above left untouched. Only the log
		-- knows about it otherwise: the backend status the run reports is
		-- unaffected by a user stopping the save pass (#375).
		local function collectCancelNote()
			if not reviewCanceledAt then
				return nil
			end
			local remaining = #processedPhotos - reviewCanceledAt
			return "The review was cancelled at photo "
				.. tostring(reviewCanceledAt)
				.. " of "
				.. tostring(#processedPhotos)
				.. ", so the last "
				.. tostring(remaining)
				.. " photo(s) were left as they were."
		end

		-- What the backend's own figures leave out of the completion: how much
		-- of the save pass was actually written, and what became of the rest.
		-- Only that pass knows either number, and only when it ran at all (#396).
		local function collectWriteNote()
			if not metadataSavePassRan then
				return nil
			end
			local parts = {}
			if savedCount + unchangedCount < #processedPhotos then
				table.insert(
					parts,
					"Metadata was written for "
						.. tostring(savedCount)
						.. " of "
						.. tostring(#processedPhotos)
						.. " photo(s)."
				)
			end
			if unchangedCount > 0 then
				table.insert(
					parts,
					"Nothing was written to "
						.. tostring(unchangedCount)
						.. " photo(s), because there was no new text for them."
				)
			end
			if discardedCount > 0 then
				table.insert(
					parts,
					tostring(discardedCount)
						.. " photo(s) were discarded in the review, so their generated metadata was removed."
				)
			end
			if noPhotoIdCount > 0 then
				table.insert(
					parts,
					tostring(noPhotoIdCount)
						.. " photo(s) were skipped because no photo ID could be resolved, so nothing was written for them."
				)
			end
			if #parts == 0 then
				return nil
			end
			return table.concat(parts, " ")
		end

		-- Show completion message based on status
		if status == "canceled" then
			-- The warnings this run had already collected used to be dropped here:
			-- a cancel reported only the generic line, while everything in
			-- runWarnings stayed invisible (#402).
			local msg = LOC("$$$/LrGeniusAI/common/TaskCanceled/Message=The task was canceled by the user.")
			local warningText = collectWarnings()
			if warningText then
				msg = msg .. "\n\nWarnings:\n" .. warningText
			end
			LrDialogs.message(LOC("$$$/LrGeniusAI/common/TaskCanceled/Title=Task Canceled"), msg, "info")
		elseif status == "allfailed" then
			-- The same shortfall as the cancel above: this branch showed the
			-- backend's error and never the warnings the run had collected (#402).
			local msg =
				LOC("$$$/LrGeniusAI/AnalyzeAndIndex/AllFailedMessage=All ^1 photos failed to process.", processed)
			local warningText = collectWarnings()
			if warningText then
				msg = msg .. "\n\nWarnings:\n" .. warningText
			end
			if not Util.nilOrEmpty(combinedError) then
				ErrorHandler.handleError(msg, combinedError)
			else
				LrDialogs.message(LOC("$$$/LrGeniusAI/common/TaskFailed/Title=Task Failed"), msg, "critical")
			end
		elseif status == "somefailed" then
			local successCount = processed - failed
			local summary = LOC(
				"$$$/LrGeniusAI/AnalyzeAndIndex/SomeFailedMessage=^1 of ^2 photos processed successfully. ^3 failed.",
				successCount,
				processed,
				failed
			)
			local writeNote = collectWriteNote()
			if writeNote then
				summary = summary .. "\n\n" .. writeNote
			end
			local warningText = collectWarnings()
			if warningText then
				summary = summary .. "\n\nWarnings:\n" .. warningText
			end
			local cancelNote = collectCancelNote()
			if cancelNote then
				summary = summary .. "\n\n" .. cancelNote
			end
			if not Util.nilOrEmpty(combinedError) then
				ErrorHandler.handleError(summary, combinedError)
			elseif cancelNote then
				LrDialogs.message("Task Canceled", summary, "info")
			else
				LrDialogs.message(LOC("$$$/LrGeniusAI/common/TaskCompleted/Title=Task Completed with Errors"), summary)
			end
		else -- success
			local msg =
				LOC("$$$/LrGeniusAI/AnalyzeAndIndex/SuccessMessage=Successfully processed ^1 photos.", processed)
			local writeNote = collectWriteNote()
			if writeNote then
				msg = msg .. "\n\n" .. writeNote
			end
			local warningText = collectWarnings()
			local cancelNote = collectCancelNote()
			if cancelNote then
				msg = msg .. "\n\n" .. cancelNote
			end
			if warningText then
				msg = msg .. "\n\nWarnings:\n" .. warningText
			end
			if cancelNote then
				LrDialogs.message("Task Canceled", msg, "info")
			elseif warningText then
				LrDialogs.message(LOC("$$$/LrGeniusAI/common/TaskCompleted/Title=Task Completed with Warnings"), msg)
			else
				LrDialogs.message(LOC("$$$/LrGeniusAI/common/TaskCompleted/Title=Task Completed"), msg, "info")
			end
		end

		log:info(
			"Tag & Describe finished: status="
				.. tostring(status)
				.. ", processed="
				.. tostring(processed)
				.. ", failed="
				.. tostring(failed)
				.. ", written="
				.. (metadataSavePassRan and tostring(savedCount) or "n/a")
				.. ", "
				.. Util.formatElapsedTime(LrDate.currentTime() - runStartedAt)
		)
	end)
end)
