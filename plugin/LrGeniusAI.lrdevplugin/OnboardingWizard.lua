OnboardingWizard = {}

---
-- First-run setup wizard.
--
-- Opens by itself once on a new installation (OnboardingWizard.showOnFirstRun,
-- from Init.lua) and from the Plug-in Manager after that.
--
-- Three tabs, in the order the pieces depend on each other: the LrGeniusAI
-- service has to be up before anything can be downloaded, then the models, then
-- the cloud services, which nobody needs to get started. One button downloads
-- everything recommended; picking a different model is a second step.
--
-- The model step is the point of the wizard: semantic search needs the SigLIP2
-- model, and the local (MLX / llama.cpp) providers do nothing until a model is
-- on disk, so this is where the user is told to fetch them rather than
-- discovering the empty state later from a greyed-out feature.
--
-- The first tab also asks for a catalog backup before anything runs (#397):
-- Lightroom counts every write LrGeniusAI makes to a photo as an edit, so the
-- photo's Edit Date moves to the time of the run and no SDK call sets it back.
-- A backup made beforehand is the only way to recover the old dates.
--
local BACKUP_HELP_URL =
	"https://github.com/LrGenius/LrGeniusAI/wiki/Getting-Started#before-you-start-back-up-your-catalog"

--- True on a computer LrGeniusAI has not been set up on: the wizard was never
--- finished or offered, and no AI model was ever chosen (which covers everyone
--- who installed before the wizard opened by itself).
function OnboardingWizard.isFirstRun(p)
	return not p.onboardingCompleted and not p.onboardingOffered and Util.nilOrEmpty(p.modelKey)
end

--- Opens the wizard on the first run, and only then: someone who closes it has
--- seen where it is, and is not asked again at every start of Lightroom.
function OnboardingWizard.showOnFirstRun()
	if not OnboardingWizard.isFirstRun(prefs) then
		return
	end
	prefs.onboardingOffered = true
	OnboardingWizard.show()
end

function OnboardingWizard.show()
	LrTasks.startAsyncTask(function()
		LrFunctionContext.callWithContext("OnboardingWizard", function(context)
			local propertyTable = LrBinding.makePropertyTable(context)

			-- Initial states with robust defaults
			propertyTable.backendRunning = SearchIndexAPI.pingServer() or false
			propertyTable.assetsReady = false
			propertyTable.writingModelReady = false
			propertyTable.recommendedSizeText = ""
			propertyTable.canDownload = false
			propertyTable.recommendedStarted = false
			propertyTable.useClip = prefs.useClip or false
			local loadedApiKeys =
				Secrets.loadInto(propertyTable, { "geminiApiKey", "chatgptApiKey", "anthropicApiKey" })
			LocalModelCatalog.initFields(propertyTable)

			local f = LrView.osFactory()
			local bind = LrView.bind
			local share = LrView.share

			local function updateBackendStatus()
				propertyTable.backendRunning = SearchIndexAPI.pingServer()
			end

			-- What the one-click button would still download. The on-device
			-- models answer through /v1/models/assets, which covers every family
			-- in one request: the same source as the Plug-in Manager's indicator,
			-- so the two cannot disagree about what is on disk.
			local function refreshModelStatus()
				local assets = SearchIndexAPI.getAssetStatus()
				local catalog = SearchIndexAPI.getLlmCatalog()
				LocalModelCatalog.refresh(propertyTable)
				if not assets or not catalog then
					propertyTable.canDownload = false
					return
				end
				local entry, installed =
					LocalModelCatalog.recommendedDownload(catalog, LocalModelCatalog.offeredEngine())
				propertyTable.assetsReady = assets.ready == true
				propertyTable.writingModelReady = installed ~= nil
				local bytes = entry and tonumber(entry.approx_bytes) or 0
				if assets.ready ~= true then
					bytes = bytes + (tonumber(assets.missing_approx_bytes) or 0)
				end
				-- Not a second time while the first download is on its way.
				propertyTable.canDownload = not propertyTable.recommendedStarted
					and (assets.ready ~= true or entry ~= nil)
				propertyTable.recommendedSizeText = bytes > 0
						and string.format("A one-time download of about %.1f GB.", bytes / 1e9)
					or ""
			end

			local function startBackend()
				propertyTable.backendRunning = "starting"
				LrTasks.startAsyncTask(function()
					SearchIndexAPI.startServer({ readyTimeoutSeconds = 30 })
					updateBackendStatus()
					refreshModelStatus()
				end)
			end

			-- Downloads run in the background behind their own progress bar, so
			-- the dialog polls instead of waiting: a model that finishes (or a
			-- backend that comes up late) has to flip the status lines here
			-- without the user reopening the wizard.
			propertyTable.keepChecksRunning = true

			-- Tied to the context rather than only to the line after the dialog
			-- returns: if anything between here and there throws, that line never
			-- runs and the loop keeps polling the backend for the rest of the
			-- Lightroom session. The cleanup handler fires on both paths.
			context:addCleanupHandler(function()
				propertyTable.keepChecksRunning = false
			end)

			LrTasks.startAsyncTask(function()
				refreshModelStatus()
				while propertyTable.keepChecksRunning do
					LrTasks.sleep(5)
					updateBackendStatus()
					refreshModelStatus()
				end
			end)

			-- Shared shape for the two local-LLM group boxes: same three rows
			-- (status, installed, pick-and-download) against different fields.
			local function localModelGroup(args)
				return f:group_box({
					title = args.title,
					fill_horizontal = 1,
					f:static_text({
						title = args.description,
						width_in_chars = 60,
					}),
					f:spacer({ height = 5 }),
					f:row({
						f:static_text({
							title = LOC("$$$/LrGeniusAI/Onboarding/ModelStatus=Status:"),
							width = share("modelLabel"),
						}),
						f:static_text({
							title = bind(args.statusKey),
							fill_horizontal = 1,
						}),
					}),
					f:row({
						f:static_text({
							title = LOC("$$$/LrGeniusAI/Onboarding/ModelInstalled=Installed:"),
							width = share("modelLabel"),
						}),
						f:static_text({
							title = bind(args.installedKey),
							fill_horizontal = 1,
						}),
					}),
					f:row({
						f:popup_menu({
							items = bind(args.choicesKey),
							value = bind(args.choiceKey),
							enabled = bind(args.supportedKey),
							width_in_chars = 32,
						}),
						f:push_button({
							title = LOC("$$$/LrGeniusAI/Onboarding/DownloadModel=Download"),
							enabled = bind({
								key = args.choiceKey,
								transform = function(v)
									return v ~= nil
								end,
							}),
							action = function()
								LocalModelCatalog.startDownload(propertyTable, args.kind)
							end,
						}),
					}),
				})
			end

			local writingModelDescription = "Smaller models are faster, larger ones write better but need more memory."

			local dialogContents = f:column({
				bind_to_object = propertyTable,
				spacing = f:control_spacing(),
				width = 650,

				f:tab_view({
					fill_horizontal = 1,

					-- BACKEND TAB
					f:tab_view_item({
						title = LOC("$$$/LrGeniusAI/Onboarding/BackendTitle=Welcome"),
						identifier = "backend",

						f:group_box({
							title = LOC("$$$/LrGeniusAI/Onboarding/WelcomeTitle=Welcome to LrGeniusAI!"),
							fill_horizontal = 1,
							f:static_text({
								title = LOC(
									"$$$/LrGeniusAI/Onboarding/WelcomeMessage=Thank you for choosing LrGeniusAI. This wizard will guide you through the initial setup to ensure everything is running smoothly."
								),
								width_in_chars = 60,
								wrap = true,
							}),
						}),

						f:group_box({
							title = "Before you start: back up your catalog",
							fill_horizontal = 1,
							f:static_text({
								title = "LrGeniusAI writes its results into your Lightroom catalog —\n"
									.. "keywords, titles, captions and its own fields. Lightroom counts\n"
									.. "each of these as an edit, so every photo LrGeniusAI processes\n"
									.. "gets the time of the run as its Edit Date. Smart collections that\n"
									.. "use Edit Date will include those photos, and the old date cannot\n"
									.. "be set back.\n"
									.. "\n"
									.. 'With "Automatically write changes into XMP" turned on in Catalog\n'
									.. "Settings, Lightroom also writes the new metadata into XMP sidecars\n"
									.. "and DNG/JPEG files, so cloud or NAS sync will upload them again.\n"
									.. "\n"
									.. "Back up your catalog before the first run, and start with a few\n"
									.. "photos.\n"
									.. "\n"
									.. "LrGeniusAI comes without any warranty. AI results can be wrong:\n"
									.. "check keywords, captions, species and edits before you rely on\n"
									.. "them. With a cloud AI provider, photo previews and metadata are\n"
									.. "sent to that provider under its terms.",
								width_in_chars = 60,
							}),
							f:spacer({ height = 5 }),
							f:row({
								f:push_button({
									title = "How to back up",
									action = function()
										LrHttp.openUrlInBrowser(BACKUP_HELP_URL)
									end,
								}),
								f:push_button({
									title = "Disclaimer",
									action = function()
										LrHttp.openUrlInBrowser(Defaults.disclaimerUrl)
									end,
								}),
							}),
						}),

						f:group_box({
							title = "LrGeniusAI service",
							fill_horizontal = 1,
							f:static_text({
								title = LOC(
									"$$$/LrGeniusAI/Onboarding/BackendDesc=A small program in the background that does the work for the plug-in. It starts with Lightroom."
								),
								width_in_chars = 60,
								wrap = true,
							}),
							f:spacer({ height = 5 }),
							f:row({
								f:static_text({
									title = LOC("$$$/LrGeniusAI/Onboarding/BackendStatus=Status:"),
									width = share("label"),
								}),
								Util.statusIcon(f, "backendRunning", function(v)
									return v == true
								end),
								f:static_text({
									title = bind({
										key = "backendRunning",
										transform = function(v)
											if v == true then
												return LOC("$$$/LrGeniusAI/Onboarding/BackendRunning=Running")
											end
											if v == "starting" then
												return LOC("$$$/LrGeniusAI/Onboarding/BackendStarting=Starting...")
											end
											return LOC("$$$/LrGeniusAI/Onboarding/BackendError=Failed to start")
										end,
									}),
									text_color = bind({
										key = "backendRunning",
										transform = function(v)
											if v == true then
												return LrColor(0, 0.8, 0)
											end
											if v == "starting" then
												return LrColor(0.8, 0.8, 0)
											end
											return LrColor(0.8, 0, 0)
										end,
									}),
								}),
								f:push_button({
									title = LOC("$$$/LrGeniusAI/common/Start=Start"),
									action = startBackend,
									enabled = bind({
										key = "backendRunning",
										transform = function(v)
											return v ~= true and v ~= "starting"
										end,
									}),
								}),
							}),
							f:spacer({ height = 5 }),
							f:static_text({
								title = LOC(
									"$$$/LrGeniusAI/Onboarding/BackendHint=If it does not start, check if another application is using port 19819 or if your firewall is blocking it."
								),
								size = "small",
								width_in_chars = 60,
								wrap = true,
							}),
						}),
					}),

					-- MODELS TAB
					f:tab_view_item({
						title = LOC("$$$/LrGeniusAI/Onboarding/ModelsTitle=AI Models"),
						identifier = "models",

						f:group_box({
							title = "Set up with one click",
							fill_horizontal = 1,
							f:static_text({
								title = "Downloads everything LrGeniusAI needs and selects it: the models for\nsearch, faces and species, and the AI that writes keywords, titles and\ncaptions. It all runs on this computer, without an account. The downloads\ncontinue in the background when you close this window.",
								width_in_chars = 60,
							}),
							f:static_text({
								title = bind("recommendedSizeText"),
								width_in_chars = 60,
							}),
							f:push_button({
								title = "Download Everything Recommended",
								enabled = bind("canDownload"),
								action = function()
									-- Clicking Download is an unambiguous request for the
									-- feature, so turn it on rather than silently doing nothing.
									propertyTable.useClip = true
									prefs.useClip = true
									propertyTable.recommendedStarted = true
									propertyTable.canDownload = false
									LocalModelCatalog.downloadRecommended(propertyTable)
								end,
							}),
							f:row({
								Util.statusIndicator(f, "assetsReady", "Search, faces and species are ready."),
							}),
							f:row({
								Util.statusIndicator(f, "writingModelReady", "The AI writing model is ready."),
							}),
							f:push_button({
								title = "Only Search, Faces and Species",
								tooltip = "For those who use a cloud service, Ollama or LM Studio for keywords and captions.",
								enabled = bind({
									key = "assetsReady",
									transform = function(v)
										return not v
									end,
								}),
								action = function()
									LrTasks.startAsyncTask(function()
										propertyTable.useClip = true
										prefs.useClip = true
										SearchIndexAPI.startAssetDownload()
										refreshModelStatus()
									end)
								end,
							}),
						}),

						-- One engine per backend, never both. A backend on this
						-- Mac ships MLX only (the release build does not compile
						-- the llamacpp feature there), and MLX is Apple silicon
						-- only, so the other box would always be a dead group
						-- reporting that its backend is unsupported. Same
						-- reasoning as in
						-- PluginInfoDialogSections.sectionsForTopOfDialog; the
						-- rule is LocalModelCatalog.engineFor.
						LocalModelCatalog.offeredEngine() == "mlx" and localModelGroup({
							kind = "mlx",
							title = "Choose a different AI writing model (optional)",
							description = writingModelDescription,
							statusKey = "mlxStatusText",
							installedKey = "mlxInstalledText",
							choicesKey = "mlxDownloadChoices",
							choiceKey = "mlxDownloadChoice",
							supportedKey = "mlxSupported",
						}) or localModelGroup({
							kind = "llm",
							title = "Choose a different AI writing model (optional)",
							description = writingModelDescription,
							statusKey = "llmStatusText",
							installedKey = "llmInstalledText",
							choicesKey = "llmDownloadChoices",
							choiceKey = "llmDownloadChoice",
							supportedKey = "llmSupported",
						}),

						f:static_text({
							title = "You can change all of this later: File > Plug-in Manager > LrGeniusAI.",
						}),
					}),

					-- PROVIDERS TAB
					f:tab_view_item({
						title = LOC("$$$/LrGeniusAI/Onboarding/ProvidersTitle=Cloud AI (optional)"),
						identifier = "providers",

						-- One box: nothing here is needed to get started. Ollama and LM
						-- Studio need no setup (they are found automatically), and the
						-- Other AI server is left to the Plug-in Manager rather than
						-- adding a third kind of field to a first-run screen.
						f:group_box({
							title = "Cloud AI (optional)",
							fill_horizontal = 1,
							f:static_text({
								title = "Not needed: the model on the AI Models tab runs on this computer, and Ollama\n"
									.. "or LM Studio are found automatically. For a cloud service, enter its key.\n"
									.. "Your own AI server (OpenRouter, llama.cpp, LiteLLM) can be added later\n"
									.. "under Plug-in Manager → Cloud AI and other servers.",
							}),
							f:spacer({ height = 5 }),
							f:row({
								f:static_text({
									title = "Google Gemini key",
									alignment = "right",
									width = share("providerLabel"),
								}),
								f:password_field({ value = bind("geminiApiKey"), width_in_chars = 36 }),
								f:push_button({
									title = "Get key",
									action = function()
										LrHttp.openUrlInBrowser("https://aistudio.google.com/app/apikey")
									end,
								}),
							}),
							f:row({
								f:static_text({
									title = "OpenAI key",
									alignment = "right",
									width = share("providerLabel"),
								}),
								f:password_field({ value = bind("chatgptApiKey"), width_in_chars = 36 }),
								f:push_button({
									title = "Get key",
									action = function()
										LrHttp.openUrlInBrowser("https://platform.openai.com/api-keys")
									end,
								}),
							}),
							f:row({
								f:static_text({
									title = "Anthropic key",
									alignment = "right",
									width = share("providerLabel"),
								}),
								f:password_field({ value = bind("anthropicApiKey"), width_in_chars = 36 }),
								f:push_button({
									title = "Get key",
									action = function()
										LrHttp.openUrlInBrowser("https://platform.claude.com/settings/keys")
									end,
								}),
							}),
						}),
					}),
				}),
			})

			local result = LrDialogs.presentModalDialog({
				title = LOC("$$$/LrGeniusAI/Onboarding/WizardTitle=LrGeniusAI Setup"),
				contents = dialogContents,
				actionVerb = LOC("$$$/LrGeniusAI/common/OK=OK"),
				cancelVerb = LOC("$$$/LrGeniusAI/common/Cancel=Cancel"),
				otherVerb = LOC("$$$/LrGeniusAI/Onboarding/Skip=Skip Setup"),
				resizable = false,
			})

			-- Stops the polling task; without this it keeps hitting the backend
			-- for the rest of the Lightroom session.
			propertyTable.keepChecksRunning = false

			if result == "cancel" then
				LrDialogs.message(
					"Setup canceled",
					"Your API keys were not saved. Run LrGeniusAI Setup again from the Plug-in Manager when you are ready.",
					"info"
				)
			elseif result == "ok" or result == "other" then
				prefs.onboardingCompleted = true
				if result == "ok" then
					-- Save settings
					Secrets.saveChanged(propertyTable, loadedApiKeys)
					prefs.useClip = propertyTable.useClip
					log:info("Onboarding wizard completed with OK.")
				else
					log:info("Onboarding wizard skipped.")
				end
			end
		end)
	end)
end

return OnboardingWizard
