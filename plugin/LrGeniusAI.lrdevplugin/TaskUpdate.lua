---@diagnostic disable: undefined-global
---luacheck: globals TaskUpdate UpdateCheck SearchIndexAPI log LrFunctionContext LrProgressScope LrDialogs LrTasks LrPathUtils LrApplication LrHttp

--[[
TaskUpdate.lua

Updates LrGeniusAI from inside Lightroom. The backend does the work: it
downloads the plugin and its own new binary, replaces both and restarts.

Flow:
  1. Guard: local backend only
  2. Fetch and validate the update manifest
  3. Show a confirmation dialog
  4. Have the backend install the update; it answers when it is done
  5. Close Lightroom, so it loads the new plugin at the next start
--]]

require("UpdateCheck")

TaskUpdate = {}

--- Formats a byte size for human display (KB / MB).
local function formatSize(bytes)
	if bytes >= 1024 * 1024 then
		return string.format("%.1f MB", bytes / (1024 * 1024))
	end
	return string.format("%.0f KB", bytes / 1024)
end

--- Says why the update needs the full installer and offers its page.
local function offerInstaller(version, releaseUrl)
	local btn = LrDialogs.confirm(
		"Full Installer Required",
		"Version "
			.. version
			.. " replaces parts that cannot be updated from inside Lightroom. Please download the installer for your computer from the releases page. Your catalog, settings and everything already analysed stay as they are.",
		"Download now",
		"Cancel"
	)
	if btn == "ok" then
		LrHttp.openUrlInBrowser(releaseUrl or "https://github.com/LrGenius/LrGeniusAI/releases/latest")
	end
end

--- Main entry point. Accepts the release info table from UpdateCheck.getLatestReleaseInfo().
function TaskUpdate.runUpdate(releaseInfo)
	if not releaseInfo or not releaseInfo.manifest_url then
		LrDialogs.message(
			LOC("$$$/LrGeniusAI/TaskUpdate/ErrorTitle=Update Error"),
			LOC(
				"$$$/LrGeniusAI/TaskUpdate/NoManifestError=No code-only update manifest found. Please download the full installer from the releases page."
			),
			"critical"
		)
		return
	end

	LrTasks.startAsyncTask(function()
		-- Step 1: Guard — automated update only works against a local backend.
		-- Check this first so remote-backend users see the right message immediately
		-- without incurring a network download first.
		if not SearchIndexAPI.isLocalBackend() then
			LrDialogs.message(
				LOC("$$$/LrGeniusAI/TaskUpdate/ErrorTitle=Update Error"),
				LOC(
					"$$$/LrGeniusAI/TaskUpdate/RemoteBackendError=The automated update is only available for local backends. Please update the backend manually on your remote server and re-install the plugin if necessary."
				),
				"critical"
			)
			return
		end

		-- Step 2: Fetch manifest
		local manifest = UpdateCheck.fetchManifest(releaseInfo.manifest_url)
		if not manifest then
			LrDialogs.message(
				LOC("$$$/LrGeniusAI/TaskUpdate/ErrorTitle=Update Error"),
				LOC(
					"$$$/LrGeniusAI/TaskUpdate/ManifestFetchError=Could not download the update manifest. Please check your internet connection."
				),
				"critical"
			)
			return
		end

		local version = manifest.version or releaseInfo.tag_name or "?"

		-- Step 2b: the release as a whole needs the installer. Whether this
		-- installation does, only the backend can tell (step 4).
		if manifest.installer_required ~= false then
			offerInstaller(version, manifest.release_url)
			return
		end

		local platform = (manifest.platforms or {})[MAC_ENV and "macos-arm64" or "windows-x64"] or {}
		local totalSize = (platform.size or 0) + ((manifest.plugin or {}).size or 0)

		-- Step 3: Confirmation dialog
		local detail = "The plugin and the backend will be downloaded ("
			.. formatSize(totalSize)
			.. ") and replaced. Your computer may ask for an administrator password. Lightroom closes when the update is done."

		local btn = LrDialogs.confirm(
			LOC("$$$/LrGeniusAI/TaskUpdate/ConfirmTitle=Install Update ^1?", version),
			detail,
			LOC("$$$/LrGeniusAI/TaskUpdate/Install=Install"),
			LOC("$$$/LrGeniusAI/common/Cancel=Cancel")
		)

		if btn ~= "ok" then
			return
		end

		-- Step 4: the backend installs the update
		local progress = LrProgressScope({ title = "Updating LrGeniusAI to " .. version })
		progress:setIndeterminate()
		progress:setCancelable(false)
		local called, ok, result, errorBody = LrTasks.pcall(SearchIndexAPI.applyUpdate, manifest)
		progress:done()
		if not called then
			ok, result, errorBody = false, ok, nil
		end

		if not ok and type(errorBody) == "table" and errorBody.installer_required then
			offerInstaller(version, errorBody.release_url)
			return
		end

		if not ok then
			log:error("TaskUpdate: update failed: " .. tostring(result))
			LrDialogs.message(
				LOC("$$$/LrGeniusAI/TaskUpdate/ErrorTitle=Update Error"),
				"The update was not installed completely:\n\n"
					.. Util.userFacingError(
						tostring((type(errorBody) == "table" and errorBody.error) or result or "Unknown error")
					),
				"critical"
			)
			return
		end

		-- Step 5: Lightroom still runs the old plugin code until it restarts.
		log:info("TaskUpdate: updated to " .. version)
		-- LrApplication.shutdown exists since Lightroom 14.3.
		if LrApplication.shutdown then
			LrDialogs.message(
				"Update Installed",
				"LrGeniusAI "
					.. version
					.. " is installed. Lightroom will now close; start it again to use the new version.",
				"info"
			)
			LrApplication.shutdown()
		else
			LrDialogs.message(
				"Update Installed",
				"LrGeniusAI " .. version .. " is installed. Please restart Lightroom now to use the new version.",
				"info"
			)
		end
	end)
end

return TaskUpdate
