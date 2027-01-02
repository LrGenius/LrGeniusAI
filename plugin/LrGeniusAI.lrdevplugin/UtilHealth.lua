-- The state of the backend and its models: waiting for it, health checks and their dialogs.
-- Part of Util; what every file needs is in Util.lua.

---
-- Frees the models the backend is holding in memory, on demand.
--
-- The backend loads the two SigLIP2 towers, the face pair and BioCLIP lazily
-- and drops them again after 30 minutes without a request. Until this existed
-- the only way to hand that memory back sooner was to quit Lightroom: the
-- plug-in called `/server/unload` from its shutdown function and nowhere else,
-- so a session that indexed a catalog and then sat idle kept several GB
-- resident with no way to release it (#405).
--
-- Nothing is lost by unloading. Each model is loaded again the next time it is
-- needed — the first analysis, search or cull after this costs a few seconds —
-- and the index, the database and the models on disk are untouched.
--
-- Deliberately does not start the backend. Unloading is only meaningful
-- against a running server, and starting one in order to empty it would be the
-- opposite of what the button is for.
function Util.unloadModelsDialog()
	if not SearchIndexAPI.pingServer() then
		LrDialogs.message(
			"AI models",
			"The backend is not running, so there are no models in memory. Nothing was changed.",
			"info"
		)
		return
	end

	if SearchIndexAPI.unloadResources() then
		log:trace("Backend models unloaded on request")
		LrDialogs.message(
			"AI models unloaded",
			"The models were released and the memory they were holding is free.\n\nThe next analysis, search or cull loads them again, which takes a few seconds.",
			"info"
		)
	else
		ErrorHandler.handleError(
			"Could not unload the AI models",
			"The backend did not answer the unload request. It may have stopped in the meantime — check the server status and try again."
		)
	end
end

function Util.waitForServerDialog(options)
	options = options or {}

	local function showVersionMismatchDialog(message)
		-- The version numbers alone are not actionable; say what to do about them.
		LrDialogs.message(
			"Plugin/Backend version mismatch",
			(message or "Version check failed.")
				.. "\n\nUpdate the LrGeniusAI plugin and the server so both run the same version, then restart Lightroom.",
			"critical"
		)
	end
	if SearchIndexAPI.pingServer() then
		local compatible, versionMessage = SearchIndexAPI.ensureVersionCompatibility()
		if compatible then
			-- Deep health check for soft warnings
			local report = Util.checkPluginHealth(options)
			if not report.healthy then
				return Util.showHealthIssuesDialog(report)
			end
			-- Check for updates via backend if enabled
			if prefs.periodicalUpdateCheck then
				LrTasks.startAsyncTask(function()
					require("UpdateCheck")
					UpdateCheck.checkForNewVersionInBackground()
				end)
			end
			return true
		end

		-- If the backend is local and currently running an older process, we can restart it
		-- once and then re-check compatibility (covers "stale backend still running").
		if SearchIndexAPI.isBackendOnLocalhost() then
			log:trace("Backend version mismatch detected; attempting local backend restart once.")

			-- Best-effort: try graceful shutdown first; structured lifecycle will escalate if needed.
			LrTasks.pcall(function()
				SearchIndexAPI.shutdownServer({
					graceSeconds = 5,
					forceWaitSeconds = 5,
					pollIntervalSeconds = 0.5,
					shutdownRequestTimeoutSeconds = 5,
				})
			end)

			LrTasks.sleep(1)
			LrTasks.pcall(function()
				SearchIndexAPI.startServer({ readyTimeoutSeconds = 120 })
			end)

			if SearchIndexAPI.pingServer() then
				local compatible2, versionMessage2 = SearchIndexAPI.ensureVersionCompatibility()
				if compatible2 then
					-- Deep health check for soft warnings
					local report = Util.checkPluginHealth(options)
					if not report.healthy then
						return Util.showHealthIssuesDialog(report)
					end
					-- Check for updates via backend if enabled
					if prefs.periodicalUpdateCheck then
						LrTasks.startAsyncTask(function()
							require("UpdateCheck")
							UpdateCheck.checkForNewVersionInBackground()
						end)
					end
					return true
				end
				versionMessage = versionMessage2 or versionMessage
			end
		end

		showVersionMismatchDialog(versionMessage)
		return false
	end

	local result = false

	LrFunctionContext.callWithContext("WaitForServerContext", function(waitContext)
		local progressScope = LrDialogs.showModalProgressDialog({
			title = LOC("$$$/lrc-ai-assistant/WaitForServer/title=LrGeniusAI"),
			caption = LOC("$$$/lrc-ai-assistant/WaitForServer/caption=Waiting for LrGeniusAI database to load..."),
			cannotCancel = false,
			functionContext = waitContext,
		})

		-- Nothing answers: start it rather than only wait for it. In a task of its
		-- own, so the dialog stays responsive and can be canceled.
		LrTasks.startAsyncTask(function()
			local started, startErr = SearchIndexAPI.startServer({ readyTimeoutSeconds = 120 })
			if not started and startErr then
				log:error("waitForServerDialog: the backend could not be started: " .. tostring(startErr))
			end
		end)

		local elapsedTime = 0
		local timeout = 120 -- 120 seconds timeout

		while not progressScope:isCanceled() and elapsedTime < timeout do
			if SearchIndexAPI.pingServer() then
				local compatible, versionMessage = SearchIndexAPI.ensureVersionCompatibility()
				progressScope:done()
				if compatible then
					-- Deep health check for soft warnings
					local report = Util.checkPluginHealth(options)
					if not report.healthy then
						result = Util.showHealthIssuesDialog(report)
					else
						-- Check for updates via backend if enabled
						if prefs.periodicalUpdateCheck then
							LrTasks.startAsyncTask(function()
								require("UpdateCheck")
								UpdateCheck.checkForNewVersionInBackground()
							end)
						end
						result = true
					end
					return
				end

				-- If we found a mismatch after the server started (likely a stale backend),
				-- restart it once and re-check.
				if SearchIndexAPI.isBackendOnLocalhost() then
					log:trace("Backend version mismatch detected after ping; restarting local backend once.")

					LrTasks.pcall(function()
						SearchIndexAPI.shutdownServer({
							graceSeconds = 5,
							forceWaitSeconds = 5,
							pollIntervalSeconds = 0.5,
							shutdownRequestTimeoutSeconds = 5,
						})
					end)
					LrTasks.sleep(1)
					LrTasks.pcall(function()
						SearchIndexAPI.startServer({ readyTimeoutSeconds = 120 })
					end)

					-- Re-check compatibility immediately (without restarting the modal loop).
					if SearchIndexAPI.pingServer() then
						local compatible2, versionMessage2 = SearchIndexAPI.ensureVersionCompatibility()
						if compatible2 then
							-- Deep health check for soft warnings
							local report = Util.checkPluginHealth(options)
							if not report.healthy then
								result = Util.showHealthIssuesDialog(report)
							else
								-- Check for updates via backend if enabled
								if prefs.periodicalUpdateCheck then
									LrTasks.startAsyncTask(function()
										require("UpdateCheck")
										UpdateCheck.checkForNewVersionInBackground()
									end)
								end
								result = true
							end
							return
						end
						versionMessage = versionMessage2 or versionMessage
					end
				end

				showVersionMismatchDialog(versionMessage)
				result = false
				return
			end
			LrTasks.sleep(0.5) -- Poll every 500ms
			elapsedTime = elapsedTime + 0.5
			progressScope:setPortionComplete(elapsedTime, timeout)
		end

		if elapsedTime >= timeout then
			progressScope:done()
			-- Diagnose and show detailed error
			local diag = SearchIndexAPI.diagnoseStartupFailure()
			Util.showDiagnosticFailureDialog(diag)
			result = false
		end
	end)

	return result
end

--- Bare check/cross icon reflecting a property, for use next to a status text
-- that says more than the icon can (a tri-state, a reason, a colour).
-- @param f the LrView factory
-- @param key name of the property driving the icon
-- @param isOk optional predicate mapping the property value to a boolean;
--        defaults to the value's own truthiness
function Util.statusIcon(f, key, isOk)
	return f:picture({
		value = LrView.bind({
			key = key,
			transform = function(value)
				local ok
				if isOk then
					ok = isOk(value)
				else
					ok = value
				end
				return _PLUGIN:resourceId(ok and "ok.png" or "nok.png")
			end,
		}),
		width = 16,
		height = 16,
	})
end

--- Read-only status indicator: a check or cross icon plus a label.
-- Used instead of a permanently disabled checkbox, which looks like a control
-- the user could toggle but cannot.
-- @param f the LrView factory
-- @param key name of the boolean property driving the icon
-- @param title the label shown next to the icon
function Util.statusIndicator(f, key, title)
	return f:row({
		spacing = f:label_spacing(),
		Util.statusIcon(f, key),
		f:static_text({ title = title }),
	})
end

function Util.showDiagnosticFailureDialog(diag)
	local f = LrView.osFactory()

	local message =
		LOC("$$$/LrGeniusAI/Health/BackendCritical=The LrGeniusAI service is not running and could not be started.")
	local hint

	if diag.binaryMissing then
		hint = LOC(
			"$$$/LrGeniusAI/Diagnostics/BinaryMissingHint=Please reinstall the LrGeniusAI plugin or check if your antivirus has quarantined the 'lrgenius-server' file."
		)
	elseif diag.portBusy then
		hint = LOC(
			"$$$/LrGeniusAI/Diagnostics/PortBusyHint=Please close other applications like Ollama or another instance of Lightroom that might be using this port."
		)
	else
		hint = LOC(
			"$$$/LrGeniusAI/Onboarding/BackendHint=If the server fails to start, check if another application is using port 19819 or if your firewall is blocking it."
		)
	end

	-- Built as a flat table and handed to f:column() in one call. Appending to
	-- an already-constructed column does nothing, which is why the log snippet
	-- below never reached the user (issue #313).
	local rows = {
		f:static_text({
			title = message,
			font = "<system/bold>",
			text_color = LrColor(1, 0, 0),
		}),
		f:static_text({
			title = LOC("$$$/LrGeniusAI/Health/FixIt=How to fix it:"),
			font = "<system/bold>",
		}),
		f:static_text({
			title = hint,
			width_in_chars = 60,
		}),
	}

	if diag.logSnippet then
		rows[#rows + 1] = f:spacer({ height = 10 })
		rows[#rows + 1] = f:static_text({ title = LOC("$$$/LrGeniusAI/Diagnostics/LogSnippet=Recent server errors:") })
		rows[#rows + 1] = f:edit_field({
			value = diag.logSnippet,
			width_in_chars = 60,
			height_in_lines = 10,
			enabled = false,
		})
	end

	local contents = f:column({
		spacing = f:control_spacing(),
		unpack(rows),
	})

	local result = LrDialogs.presentModalDialog({
		title = LOC("$$$/LrGeniusAI/Health/DialogTitle=LrGeniusAI System Check"),
		contents = contents,
		actionVerb = LOC("$$$/LrGeniusAI/Health/OpenWizard=Run Setup Wizard"),
		cancelVerb = LOC("$$$/LrGeniusAI/common/Close=Close"),
	})

	if result == "ok" then
		OnboardingWizard.show()
	end
end

function Util.checkPluginHealth(options)
	options = options or {}
	local health = SearchIndexAPI.getDetailedHealth()
	local report = {
		healthy = true,
		critical = false,
		issues = {},
		diagnostics = nil,
	}

	if not health.backend then
		report.healthy = false
		report.critical = true
		report.diagnostics = SearchIndexAPI.diagnoseStartupFailure()
		table.insert(report.issues, {
			title = LOC("$$$/LrGeniusAI/Health/BackendFailed=The LrGeniusAI service is not reachable."),
			hint = LOC(
				"$$$/LrGeniusAI/Health/BackendCritical=The LrGeniusAI service is not running and could not be started."
			),
			critical = true,
		})
	end

	if not health.clip and (options.requireClip or prefs.useClip) then
		report.healthy = false
		table.insert(report.issues, {
			title = LOC("$$$/LrGeniusAI/Health/ClipMissing=AI search model is missing."),
			hint = LOC(
				"$$$/LrGeniusAI/Health/ClipMissingHint=Smart photo search will be disabled. You can download the model in the Setup Wizard."
			),
			critical = false,
		})
	end

	if not SearchIndexAPI.hasAnyLlmProvider(health) then
		report.healthy = false
		table.insert(report.issues, {
			title = LOC("$$$/LrGeniusAI/Health/ApiKeysMissing=No AI providers configured for AI generation."),
			hint = "Download a local AI model, start Ollama or LM Studio, or add a key or your own AI server "
				.. "under Plug-in Manager → Cloud AI and other servers to generate keywords and descriptions.",
			critical = options.requireProviders == true,
		})
		if options.requireProviders then
			report.critical = true
		end
	end

	return report
end

function Util.showHealthIssuesDialog(report)
	local f = LrView.osFactory()

	local issues = report.issues or {}

	-- A dialog that says "we found some issues" and then lists none tells the
	-- user nothing they can act on, which is exactly the failure the "errors
	-- must surface" rule exists to prevent. If the report ever arrives without
	-- its reasons, say so and point at the log rather than showing a blank box.
	if #issues == 0 then
		issues = {
			{
				title = "The system check reported a problem but could not identify it.",
				hint = "Please open Plug-in Manager > LrGeniusAI > Show logfile and include the log if you report this.",
				critical = false,
			},
		}
	end

	-- Children must be passed to f:column() in one go: the view is built from
	-- this table at construction time, so rows appended to the finished column
	-- afterwards are silently dropped and never rendered (issue #313).
	local rows = {
		f:static_text({
			title = LOC(
				"$$$/LrGeniusAI/Health/IssuesFound=We found some issues that might prevent the plugin from working correctly:"
			),
			font = "<system/bold>",
		}),
	}

	for _, issue in ipairs(issues) do
		rows[#rows + 1] = f:row({
			f:static_text({
				title = "• " .. issue.title,
				text_color = issue.critical and LrColor(1, 0, 0) or LrColor(0.8, 0.8, 0),
				font = issue.critical and "<system/bold>" or "<system>",
			}),
		})
		rows[#rows + 1] = f:row({
			f:spacer({ width = 20 }),
			f:static_text({
				title = issue.hint,
				width_in_chars = 60,
				size = "small",
			}),
		})
	end

	local contents = f:column({
		spacing = f:control_spacing(),
		unpack(rows),
	})

	local result = LrDialogs.presentModalDialog({
		title = LOC("$$$/LrGeniusAI/Health/DialogTitle=LrGeniusAI System Check"),
		contents = contents,
		actionVerb = report.critical and LOC("$$$/LrGeniusAI/Health/OpenWizard=Run Setup Wizard")
			or LOC("$$$/LrGeniusAI/Health/IgnoreAndContinue=Ignore and Continue"),
		cancelVerb = LOC("$$$/LrGeniusAI/common/Cancel=Cancel"),
		otherVerb = not report.critical and LOC("$$$/LrGeniusAI/Health/OpenWizard=Run Setup Wizard") or nil,
	})

	if result == "ok" then
		if report.critical then
			OnboardingWizard.show()
			return false
		else
			return true -- Ignored and continue
		end
	elseif result == "other" then
		OnboardingWizard.show()
		return false
	end

	return false
end

---
-- The on-device model families an indexing run needs, given its `tasks` array.
--
-- Only the models the backend loads itself are listed. `metadata` runs on an
-- LLM, so it has no entry — a metadata-only run needs nothing downloaded.
--
-- `cull` maps to the face model because the fast cull ingest still scores face
-- quality (the backend's `compute_faces = has_task("faces") || cull_pass`);
-- it deliberately skips the embedding, so it does not need `clip`.
--
-- @param tasks table Array of task names as sent to /v1/index/photos.
-- @return table Array of family ids, in the order /v1/models/assets reports them.
--
function Util.requiredModelFamilies(tasks)
	if type(tasks) ~= "table" then
		return {}
	end
	local needed = {}
	for _, task in ipairs(tasks) do
		if task == "embeddings" then
			needed.clip = true
			needed.aesthetic = true
		elseif task == "faces" then
			-- Eye state, smile and gaze are read from the faces found, by a
			-- model of their own (MediaPipe's face mesh and blendshapes).
			needed.face = true
			needed.face_state = true
		elseif task == "cull" then
			-- The fast cull ingest also scores each photo's aesthetic, and
			-- finds its subject to measure focus on it.
			needed.face = true
			needed.face_state = true
			needed.aesthetic = true
			needed.subject = true
		elseif task == "species" then
			needed.bioclip = true
		end
	end
	-- Fixed order rather than pairs(): the result reaches a dialog, and a list
	-- that reshuffles between runs reads like a different problem each time.
	local result = {}
	for _, id in ipairs({ "clip", "aesthetic", "face", "face_state", "subject", "bioclip" }) do
		if needed[id] then
			table.insert(result, id)
		end
	end
	return result
end

---
-- Which of the families a run needs are not downloaded yet.
--
-- Takes the `families` array from /v1/models/assets. A family the run does not
-- need is ignored however unready it is, and a required family the backend
-- does not report at all is treated as present: an older backend that has
-- never heard of it must not block a run it can perform perfectly well.
--
-- @param families table `families` from /v1/models/assets.
-- @param requiredIds table Array of family ids from Util.requiredModelFamilies.
-- @return table Array of { id, name, approx_bytes } per missing family, in required order.
--
function Util.missingModelFamilies(families, requiredIds)
	if type(families) ~= "table" or type(requiredIds) ~= "table" then
		return {}
	end
	local byId = {}
	for _, family in ipairs(families) do
		if type(family) == "table" and family.id then
			byId[family.id] = family
		end
	end
	local missing = {}
	for _, id in ipairs(requiredIds) do
		local family = byId[id]
		if family ~= nil and not family.ready then
			table.insert(missing, {
				id = id,
				name = family.name or id,
				approx_bytes = tonumber(family.approx_bytes) or 0,
			})
		end
	end
	return missing
end

---
-- A download size a person can judge a "download now?" prompt against.
--
-- Picks the unit rather than always reporting GB: the face model is ~0.09 GB,
-- which reads as "nothing is there" next to a real figure of 94 MB.
--
-- @param bytes number Size in bytes.
-- @return string e.g. "94 MB" or "2.3 GB".
--
function Util.formatDownloadSize(bytes)
	local n = tonumber(bytes) or 0
	if n < 0 then
		n = 0
	end
	if n >= 1e9 then
		return string.format("%.1f GB", n / 1e9)
	end
	return string.format("%.0f MB", n / 1e6)
end

---
-- One paragraph for the Plug-in Manager about the face recognizer, from
-- GET /v1/faces/recognizer.
-- @param state table The backend's answer.
-- @return string
--
function Util.faceRecognizerSummary(state)
	if type(state) ~= "table" or type(state.recognizers) ~= "table" then
		return "Unknown: the backend did not say which face recognizer it uses."
	end
	local active
	for _, r in ipairs(state.recognizers) do
		if r.id == state.active then
			active = r
		end
	end
	if not active then
		return "Unknown: the backend did not say which face recognizer it uses."
	end
	local text = "In use: " .. tostring(active.name) .. ". " .. tostring(active.description or "")
	if type(state.warnings) == "table" and state.warnings[1] then
		text = text .. "\n" .. tostring(state.warnings[1])
	end
	return text
end
