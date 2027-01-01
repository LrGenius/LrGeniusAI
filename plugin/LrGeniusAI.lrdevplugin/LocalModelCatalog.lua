---
-- Shared view-model for the two local LLM backends (llama.cpp and MLX).
--
-- Both the plug-in settings dialog and the onboarding wizard need the same
-- picture of "what can this machine run, what is installed, what can I
-- download", so the mapping from /v1/llm/catalog + /v1/llm/status onto property-table
-- fields lives here instead of being written twice.
--
-- Fields written into the caller's property table:
--   llmSupported, llmStatusText, llmInstalledText, llmDownloadChoices, llmDownloadChoice
--   mlxSupported, mlxStatusText, mlxInstalledText, mlxDownloadChoices, mlxDownloadChoice
--
LocalModelCatalog = {}

---
-- Which local engine the settings dialog and the onboarding wizard offer:
-- "mlx" or "llm" (llama.cpp). Exactly one, chosen by where the backend runs.
--
-- A backend on this Mac is the macOS build, which ships MLX only (the release
-- does not compile the `llamacpp` feature there). Any other backend runs
-- llama.cpp or nothing: Windows, and the Docker images, which are Linux and
-- run llama.cpp in their -vulkan and -cuda variants. A Mac using a backend
-- like that has to be offered llama.cpp, or it could never pick or download a
-- model for it.
--
-- @param isMac boolean MAC_ENV
-- @param isLocalBackend boolean SearchIndexAPI.isLocalBackend()
-- @return string "mlx" or "llm"
function LocalModelCatalog.engineFor(isMac, isLocalBackend)
	if isMac and isLocalBackend then
		return "mlx"
	end
	return "llm"
end

--- `engineFor` for this computer and the backend it is set up to use.
function LocalModelCatalog.offeredEngine()
	return LocalModelCatalog.engineFor(MAC_ENV, SearchIndexAPI.isLocalBackend() and true or false)
end

---
-- Seeds the fields with safe "still checking" values.
--
-- The `*Supported` gates start false so nothing is clickable until the backend
-- has confirmed it can actually run that engine; the status line stays readable
-- and says why the rest is greyed out. Hiding the controls outright is not an
-- option: per the SDK, a hidden view still occupies its full layout space,
-- which would leave a blank hole.
--
function LocalModelCatalog.initFields(propertyTable)
	propertyTable.llmDownloadChoices = {}
	propertyTable.llmDownloadChoice = nil
	propertyTable.llmStatusText = LOC("$$$/LrGeniusAI/LocalModel/Checking=Checking for local models...")
	propertyTable.llmInstalledText = ""
	propertyTable.llmSupported = false

	-- MLX is deliberately a separate group from the llama.cpp one: the two hold
	-- different model formats (a GGUF file versus a model directory) and can
	-- each have their own model resident, so merging them into one control
	-- would misrepresent what is installed.
	propertyTable.mlxDownloadChoices = {}
	propertyTable.mlxDownloadChoice = nil
	propertyTable.mlxStatusText = LOC("$$$/LrGeniusAI/MlxModel/Checking=Checking for MLX models...")
	propertyTable.mlxInstalledText = ""
	propertyTable.mlxSupported = false
end

--- The picker value of "Other model from Hugging Face…".
LocalModelCatalog.CUSTOM_CHOICE = "hf:other"

-- Formats the catalog entries as picker items, appending the download size,
-- and ends the list with "Other model from Hugging Face…": the curated list
-- covers what has been tested, not everything a user may want to run (#341).
-- It is an item rather than a field of its own so the section does not grow;
-- the field only appears, in a dialog, once it is picked.
local function toDownloadChoices(entries)
	local choices = {}
	for _, entry in ipairs(entries or {}) do
		if not entry.installed then
			local gb = entry.approx_bytes and string.format(" (%.1f GB)", entry.approx_bytes / 1e9) or ""
			table.insert(choices, { title = (entry.label or entry.id) .. gb, value = entry.id })
		end
	end
	table.insert(choices, { title = "Other model from Hugging Face…", value = LocalModelCatalog.CUSTOM_CHOICE })
	return choices
end

-- Keeps the picker's selection pointing at something the list still offers.
--
-- Callers refresh periodically, and a model that finishes downloading drops out
-- of `downloadable`; the id selected before would otherwise linger and keep the
-- Download button live for an entry that is no longer there.
local function pickValidChoice(choices, current)
	for _, choice in ipairs(choices) do
		if choice.value == current then
			return current
		end
	end
	return choices[1] and choices[1].value or nil
end

-- The llama.cpp half of /v1/llm/catalog + /v1/llm/status.
local function updateLlamaCppFields(propertyTable, catalog, status)
	if catalog.supported == false then
		propertyTable.llmStatusText =
			"This version cannot run a model itself; use Ollama, LM Studio or another AI server."
		propertyTable.llmDownloadChoices = {}
		-- Also clear the selection, not just the list: the Download button is
		-- gated on it, and a choice left over from an earlier refresh would
		-- otherwise stay clickable against a backend that cannot serve it.
		propertyTable.llmDownloadChoice = nil
		propertyTable.llmSupported = false
		return
	end
	propertyTable.llmSupported = true

	local names = {}
	for _, m in ipairs(catalog.installed or {}) do
		table.insert(names, m.name or "?")
	end
	propertyTable.llmInstalledText = #names > 0 and table.concat(names, ", ")
		or LOC("$$$/LrGeniusAI/LocalModel/NoneInstalled=none yet")

	local choices = toDownloadChoices(catalog.downloadable)
	propertyTable.llmDownloadChoices = choices
	propertyTable.llmDownloadChoice = pickValidChoice(choices, propertyTable.llmDownloadChoice)

	if status ~= nil and status.status == "loaded" then
		-- The per-photo window is what a user has to keep Max Tokens under, so
		-- that is the number to show; n_ctx alone reads as far more room than
		-- any one photo gets. Older backends do not send n_ctx_seq.
		propertyTable.llmStatusText = LOC(
			"$$$/LrGeniusAI/LocalModel/Loaded=Loaded: ^1 (^2 tokens per photo, ^3 parallel)",
			tostring(status.model_path or "?"),
			tostring(status.n_ctx_seq or status.n_ctx or "?"),
			tostring(status.n_parallel or "?")
		)
	elseif #names > 0 then
		propertyTable.llmStatusText =
			LOC("$$$/LrGeniusAI/LocalModel/ReadyNotLoaded=Installed and ready; loads on first use.")
	else
		propertyTable.llmStatusText = LOC("$$$/LrGeniusAI/LocalModel/NothingInstalled=No local model installed yet.")
	end
end

-- The MLX half of the same payload. Absent entirely when talking to an older
-- backend, which must read as "not available" rather than as an error.
local function updateMlxFields(propertyTable, catalog, status)
	local mlx = catalog.mlx
	if mlx == nil then
		propertyTable.mlxStatusText = LOC("$$$/LrGeniusAI/MlxModel/Unsupported=This backend does not support MLX.")
		propertyTable.mlxDownloadChoices = {}
		propertyTable.mlxDownloadChoice = nil
		propertyTable.mlxSupported = false
		return
	end
	if mlx.supported == false then
		-- The backend explains *why* (not Apple silicon, or the helper is
		-- missing); pass it through rather than inventing a reason.
		propertyTable.mlxStatusText = mlx.reason
			or LOC("$$$/LrGeniusAI/MlxModel/Unavailable=MLX is not available on this system.")
		propertyTable.mlxDownloadChoices = {}
		propertyTable.mlxDownloadChoice = nil
		propertyTable.mlxSupported = false
		return
	end
	propertyTable.mlxSupported = true

	local mlxNames = {}
	for _, m in ipairs(mlx.installed or {}) do
		table.insert(mlxNames, m.name or "?")
	end
	propertyTable.mlxInstalledText = #mlxNames > 0 and table.concat(mlxNames, ", ")
		or LOC("$$$/LrGeniusAI/MlxModel/NoneInstalled=none yet")

	local mlxChoices = toDownloadChoices(mlx.downloadable)
	propertyTable.mlxDownloadChoices = mlxChoices
	propertyTable.mlxDownloadChoice = pickValidChoice(mlxChoices, propertyTable.mlxDownloadChoice)

	local mlxStatus = status and status.mlx
	if mlxStatus ~= nil and mlxStatus.status == "loaded" then
		propertyTable.mlxStatusText =
			LOC("$$$/LrGeniusAI/MlxModel/Loaded=Loaded: ^1", tostring(mlxStatus.model_name or "?"))
	elseif #mlxNames > 0 then
		propertyTable.mlxStatusText =
			LOC("$$$/LrGeniusAI/MlxModel/ReadyNotLoaded=Installed and ready; loads on first use.")
	else
		propertyTable.mlxStatusText = LOC("$$$/LrGeniusAI/MlxModel/NothingInstalled=No MLX model installed yet.")
	end
end

---
-- Refreshes both local-model sections from /v1/llm/catalog and /v1/llm/status.
--
-- Everything here is best-effort: the backend may be down, or built without
-- local-model support, and neither should break the calling dialog. Runs in
-- its own async task, so callers may invoke it from any context.
--
function LocalModelCatalog.refresh(propertyTable)
	LrTasks.startAsyncTask(function()
		local catalog = SearchIndexAPI.getLlmCatalog()
		if catalog == nil then
			propertyTable.llmStatusText = LOC(
				"$$$/LrGeniusAI/LocalModel/Unreachable=The backend is not running yet — local models will appear once it starts."
			)
			propertyTable.mlxStatusText = LOC(
				"$$$/LrGeniusAI/MlxModel/Unreachable=The backend is not running yet — MLX models will appear once it starts."
			)
			propertyTable.llmSupported = false
			propertyTable.mlxSupported = false
			propertyTable.llmDownloadChoice = nil
			propertyTable.mlxDownloadChoice = nil
			return
		end

		local status = SearchIndexAPI.getLlmStatus()

		-- The two backends are independent: a build without the `llamacpp`
		-- feature still reports a usable MLX backend, so neither half may
		-- return out of the other's update.
		updateLlamaCppFields(propertyTable, catalog, status)
		updateMlxFields(propertyTable, catalog, status)
	end)
end

---
-- What to do once a download has finished: show the new model in the calling
-- dialog, and offer to make it the model the tasks use.
--
-- The settings dialog does not poll the catalog, so without the refresh here a
-- finished model stayed listed as downloadable until the dialog was reopened.
--
-- @param propertyTable table The calling dialog's fields.
-- @param provider string "mlx" or "llamacpp" — the provider the model runs under.
--
function LocalModelCatalog.onDownloaded(propertyTable, provider)
	return function(name)
		-- The dialog may have been closed during a long download; a refresh of
		-- its fields must not turn a finished download into an error.
		LrTasks.pcall(LocalModelCatalog.refresh, propertyTable)
		if Util.nilOrEmpty(name) then
			LrDialogs.message(
				"AI writing model",
				"Local AI model downloaded. Select it as the model for AI metadata.",
				"info"
			)
			return
		end
		local answer = LrDialogs.confirm(
			"Local AI model downloaded",
			name .. " is ready. Use it for AI metadata from now on?",
			"Use it",
			"Later"
		)
		if answer == "ok" then
			prefs.modelKey = provider .. "::" .. name
			prefs.ai = provider
		end
	end
end

---
-- The text of the confirmation shown before a model from Hugging Face is
-- downloaded: what it is, how big, how much memory it needs against what the
-- computer has, and the check's warnings.
--
-- @param check table The /v1/llm/downloads/check response.
-- @param memBytes number|nil This computer's memory, when known.
-- @return string
--
function LocalModelCatalog.customDownloadSummary(check, memBytes)
	local lines = {}
	local kind = check.model_type or check.quant
	table.insert(lines, check.repo .. (kind and (" (" .. kind .. ")") or ""))

	local size = string.format("%.1f GB to download", (tonumber(check.approx_bytes) or 0) / 1e9)
	local ram = tonumber(check.est_ram_gb)
	local memGb = tonumber(memBytes) and memBytes / (1024 * 1024 * 1024) or nil
	local need = ""
	if ram then
		need = string.format(", needs about %.0f GB of memory", ram)
		if memGb then
			need = need .. string.format(" — this computer has %.0f GB", memGb)
		end
	end
	table.insert(lines, size .. need .. ".")
	-- Lightroom and the system need their share of the same memory: a 16 GB
	-- Mac swapped hard on a model that needs about 11 GB (#341), so anything
	-- above 60% of the total is worth a warning.
	if ram and memGb and ram > memGb * 0.6 then
		table.insert(
			lines,
			"That is more than this computer can comfortably spare: expect it to be very slow, or to fail. "
				.. "A smaller or more strongly quantized version will run better."
		)
	end
	for _, warning in ipairs(check.warnings or {}) do
		table.insert(lines, warning)
	end
	return table.concat(lines, "\n\n")
end

---
-- Asks for a Hugging Face model, checks it, and downloads it once the user
-- has seen what it costs.
--
-- The field lives in a dialog that only opens when "Other model from Hugging
-- Face…" is picked, so the settings section and the setup wizard stay as they
-- are for everyone who uses the curated list.
--
local function downloadCustom(propertyTable, isMlx)
	local provider = isMlx and "mlx" or "llamacpp"
	local prefKey = isMlx and "customMlxRepo" or "customGgufRepo"
	LrFunctionContext.callWithContext("CustomModelDownload", function(context)
		local props = LrBinding.makePropertyTable(context)
		props.repo = prefs[prefKey] or ""
		local f = LrView.osFactory()
		local hint = isMlx
				and "Paste the name or the page address of an MLX vision model on Hugging Face.\n" .. "It is checked before anything is downloaded."
			or "Paste the name or the page address of a GGUF vision model on Hugging Face.\n"
				.. "Add :Q5_K_M or similar to pick a quantization (default Q4_K_M).\n"
				.. "It is checked before anything is downloaded."
		local contents = f:column({
			bind_to_object = props,
			spacing = f:control_spacing(),
			f:row({
				f:static_text({ title = "Hugging Face model" }),
				f:edit_field({
					value = LrView.bind("repo"),
					placeholder_string = isMlx and "mlx-community/gemma-3-12b-it-qat-4bit"
						or "ggml-org/gemma-3-12b-it-GGUF",
					width_in_chars = 42,
				}),
			}),
			f:static_text({ title = hint }),
		})
		local result = LrDialogs.presentModalDialog({
			title = isMlx and "Download another MLX model" or "Download another model",
			contents = contents,
			actionVerb = "Check",
		})
		local repo = tostring(props.repo or ""):gsub("^%s+", ""):gsub("%s+$", "")
		if result ~= "ok" or repo == "" then
			return
		end
		prefs[prefKey] = repo

		local check, checkErr = SearchIndexAPI.checkLlmRepo(repo, provider)
		if not check then
			ErrorHandler.handleError("This model cannot be used", checkErr)
			return
		end
		local onDone = LocalModelCatalog.onDownloaded(propertyTable, provider)
		if check.already_installed then
			onDone(check.installed_name)
			return
		end

		local okMem, memBytes = LrTasks.pcall(function()
			return LrSystemInfo.memSize()
		end)
		local answer = LrDialogs.confirm(
			"Download " .. tostring(check.installed_name) .. "?",
			LocalModelCatalog.customDownloadSummary(check, okMem and memBytes or nil),
			"Download",
			"Cancel"
		)
		if answer ~= "ok" then
			return
		end
		local started, startErr =
			SearchIndexAPI.startLlmDownload({ repo = repo, engine = provider, revision = check.revision }, onDone)
		if not started then
			ErrorHandler.handleError("Error downloading the model", startErr)
			return
		end
		LocalModelCatalog.refresh(propertyTable)
	end)
end

---
-- The model a first-time user should get, from /v1/llm/catalog: the entry of
-- this backend's engine whose label says "(recommended)".
--
-- @param catalog table|nil The catalog response.
-- @param engine string "mlx" or "llm", as from offeredEngine().
-- @return table|nil entry What to download, or nil when there is nothing to.
-- @return string|nil installed The name of a model that is already there.
--
function LocalModelCatalog.recommendedDownload(catalog, engine)
	local half = catalog or {}
	if engine == "mlx" then
		half = half.mlx or {}
	end
	if half.supported ~= true then
		return nil
	end
	for _, model in ipairs(half.installed or {}) do
		if model.name then
			return nil, model.name
		end
	end
	for _, entry in ipairs(half.downloadable or {}) do
		if not entry.installed and tostring(entry.label):lower():find("(recommended)", 1, true) then
			return entry
		end
	end
	return nil
end

---
-- Makes a local model the one the tasks use, unless the user has chosen one.
--
-- @return boolean Whether it was set.
--
function LocalModelCatalog.useIfNoneChosen(engine, name)
	if not Util.nilOrEmpty(prefs.modelKey) then
		return false
	end
	local provider = engine == "mlx" and "mlx" or "llamacpp"
	prefs.modelKey = provider .. "::" .. name
	prefs.ai = provider
	return true
end

---
-- Gets a new installation ready with one click: downloads the on-device models
-- (search, faces, species) and the recommended writing model, and selects the
-- latter for the tasks. What is already there is not downloaded again.
--
-- Runs in its own task. Every failure ends in a dialog: startAssetDownload
-- reports its own, the writing model's is reported here.
--
-- @param propertyTable table The calling dialog's fields, refreshed. Its
--   `recommendedStarted` is cleared when the writing model did not start.
--
function LocalModelCatalog.downloadRecommended(propertyTable)
	LrTasks.startAsyncTask(function()
		local engine = LocalModelCatalog.offeredEngine()
		local catalog, catalogErr = SearchIndexAPI.getLlmCatalog()
		SearchIndexAPI.startAssetDownload()

		if not catalog then
			propertyTable.recommendedStarted = false
			ErrorHandler.handleError("The AI writing model could not be downloaded", catalogErr)
			return
		end
		local entry, installed = LocalModelCatalog.recommendedDownload(catalog, engine)
		if installed then
			LocalModelCatalog.useIfNoneChosen(engine, installed)
			return
		end
		if not entry then
			local half = engine == "mlx" and (catalog.mlx or {}) or catalog
			LrDialogs.message(
				"No AI writing model for this computer",
				(half.reason or "This LrGeniusAI service cannot run a writing model itself.")
					.. "\n\nSearch, faces and species work without one. For keywords, titles and captions, use "
					.. "Ollama, LM Studio or a cloud service: see the Cloud AI tab.",
				"warning"
			)
			return
		end

		local started, startErr = SearchIndexAPI.startLlmDownload(entry.id, function(name)
			-- The dialog may have been closed during the download.
			LrTasks.pcall(LocalModelCatalog.refresh, propertyTable)
			if Util.nilOrEmpty(name) then
				LrDialogs.message(
					"AI writing model downloaded",
					"Choose it as the AI model in Library > Plug-in Extras > Tag & Describe Photos.",
					"info"
				)
			elseif LocalModelCatalog.useIfNoneChosen(engine, name) then
				LrDialogs.message(
					"The AI writing model is ready",
					"Select a few photos and choose Library > Plug-in Extras > Tag & Describe Photos.",
					"info"
				)
			else
				LrDialogs.message(
					"The AI writing model is ready",
					name .. " is downloaded. Your chosen AI model has not been changed.",
					"info"
				)
			end
		end)
		if not started then
			propertyTable.recommendedStarted = false
			ErrorHandler.handleError("The AI writing model could not be downloaded", startErr)
			return
		end
		LocalModelCatalog.refresh(propertyTable)
	end)
end

---
-- Starts the download of the model currently picked in one of the two sections.
--
-- Both engines share one download endpoint and one progress bar: the catalog id
-- alone picks the backend, so there is a single download queue rather than two
-- that could both claim the network.
--
-- @param propertyTable table Holds the `llmDownloadChoice`/`mlxDownloadChoice`.
-- @param kind string "llm" (llama.cpp/GGUF) or "mlx".
--
function LocalModelCatalog.startDownload(propertyTable, kind)
	local isMlx = kind == "mlx"
	local choice = isMlx and propertyTable.mlxDownloadChoice or propertyTable.llmDownloadChoice
	if not choice then
		return
	end

	LrTasks.startAsyncTask(function()
		if choice == LocalModelCatalog.CUSTOM_CHOICE then
			downloadCustom(propertyTable, isMlx)
			return
		end
		local ok, err = SearchIndexAPI.startLlmDownload(
			choice,
			LocalModelCatalog.onDownloaded(propertyTable, isMlx and "mlx" or "llamacpp")
		)
		if not ok then
			ErrorHandler.handleError(
				isMlx and LOC("$$$/LrGeniusAI/MlxDownload/ErrorTitle=Error downloading MLX model")
					or LOC("$$$/LrGeniusAI/LlmDownload/ErrorTitle=Error downloading local AI model"),
				err
			)
			return
		end
		-- Reflect the "downloading" state right away; onDownloaded refreshes
		-- again once the model has arrived.
		LocalModelCatalog.refresh(propertyTable)
	end)
end

return LocalModelCatalog
