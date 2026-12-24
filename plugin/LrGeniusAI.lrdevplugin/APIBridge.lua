-- The browser pages under /v1/ui/, the agent chat, and the agent bridge.
-- Part of SearchIndexAPI; the request code it uses is in APISearchIndex.lua.

---
-- URL of the People page the plugin opens in the browser.
-- Carries the catalog's db_path so the page's own requests bind the same
-- catalog the plugin talks to — the backend accepts it from the query string
-- exactly like it does from `_request`'s injected copy.
-- @return string
--- The address of a /v1/ui/ page, with the catalog's db_path and the access
--- token the page needs.
local function uiPageUrl(key)
	local url = SearchIndexAPI.url(key)
	if SearchIndexAPI.isLocalBackend() then
		local dbPath = SearchIndexAPI._getDbPath()
		if dbPath then
			url = url .. "?db_path=" .. SearchIndexAPI._urlEncode(dbPath)
		end
	end
	-- The page sends the access token with its own requests. In the
	-- fragment, which the browser never sends anywhere: not to the backend's
	-- log, not in a Referer.
	local token = SearchIndexAPI.backendToken()
	if token then
		url = url .. "#token=" .. SearchIndexAPI._urlEncode(token)
	end
	return url
end

function SearchIndexAPI.getPeopleUiUrl()
	return uiPageUrl("UI_PEOPLE")
end

function SearchIndexAPI.getCustomFieldsUiUrl()
	return uiPageUrl("UI_CUSTOM_FIELDS")
end

function SearchIndexAPI.getSearchUiUrl()
	return uiPageUrl("UI_SEARCH")
end

---
-- Hands the search page what only Lightroom knows: the catalog, the current
-- view and selection as photo IDs, the last search options. The page reads
-- it back from the backend; a refresh posts it again.
-- @param context table `{ catalog_id, scopes = { view = { label, photo_ids }, selection = { photo_ids } }, defaults, history }`
-- @return table|nil `{ revision }`, or nil, err
function SearchIndexAPI.setSearchUiContext(context)
	local result, err = SearchIndexAPI._request("POST", SearchIndexAPI.url("UI_SEARCH_CONTEXT"), context, 60)
	if err then
		log:error("setSearchUiContext failed: " .. tostring(err))
	end
	return result, err
end

---
-- Take everything a /v1/ui/ page queued for the plugin. Draining is destructive:
-- each action is handed out exactly once, so the caller must act on what it
-- gets back rather than polling again for it.
-- @param page string|nil "people" (the default) or "search": each page has
--   its own queue, so two tasks never take each other's actions.
-- @return table|nil { status, actions = { ... }, page_open } or nil, err
function SearchIndexAPI.takeUiActions(page)
	local url = SearchIndexAPI.url("UI_ACTIONS")
	if page then
		url = url .. "?page=" .. SearchIndexAPI._urlEncode(page)
	end
	local result, err = SearchIndexAPI._request("GET", url, nil, 10)
	if err then
		log:error("takeUiActions failed: " .. err)
		return nil, err
	end
	return result
end

---
-- Opens an agent chat. Needs the agent token — the same one AI apps use for
-- /mcp — and the local model to chat with. Returns { session_id, token, page },
-- where `page` is the path to open, carrying the chat's own token in its
-- fragment; or nil, err when the backend refused (its message says why, e.g.
-- that the agent bridge is off).
-- @param agentToken string
-- @param body table { provider, model, llm_n_ctx?, llm_n_parallel?, llm_gpu_layers? }
function SearchIndexAPI.openChatSession(agentToken, body)
	local result, err = SearchIndexAPI._request(
		"POST",
		SearchIndexAPI.url("CHAT_SESSIONS"),
		body,
		30,
		{ headers = { { field = "Authorization", value = "Bearer " .. (agentToken or "") } } }
	)
	if err then
		log:error("openChatSession failed: " .. tostring(err))
	end
	return result, err
end

---
-- Agent bridge: the calls AgentBridge.lua makes. Each returns the decoded
-- answer, or nil, err, status, errorBody — the bridge re-registers when the
-- backend no longer knows its session (status 401, errorBody.reregister).
local function agentHeaders(token)
	return { { field = "X-LrGenius-Bridge-Token", value = token or "" } }
end

function SearchIndexAPI.agentRegister(body)
	return SearchIndexAPI._request("POST", SearchIndexAPI.url("AGENT_BRIDGE"), body, 10, { quiet = true })
end

function SearchIndexAPI.agentUnregister(token)
	return SearchIndexAPI._request(
		"DELETE",
		SearchIndexAPI.url("AGENT_BRIDGE"),
		{},
		5,
		{ headers = agentHeaders(token), quiet = true }
	)
end

function SearchIndexAPI.getAgentBridgeStatus()
	return SearchIndexAPI._request("GET", SearchIndexAPI.url("AGENT_BRIDGE"), nil, 5, { quiet = true })
end

function SearchIndexAPI.agentClaimCommands(token)
	return SearchIndexAPI._request(
		"GET",
		SearchIndexAPI.url("AGENT_COMMANDS"),
		nil,
		10,
		{ headers = agentHeaders(token), quiet = true }
	)
end

function SearchIndexAPI.agentPostResult(token, commandId, reply)
	return SearchIndexAPI._request(
		"POST",
		SearchIndexAPI.url("AGENT_COMMANDS", commandId, "result"),
		reply,
		30,
		{ headers = agentHeaders(token) }
	)
end

function SearchIndexAPI.agentPostProgress(token, commandId, progress)
	return SearchIndexAPI._request(
		"POST",
		SearchIndexAPI.url("AGENT_COMMANDS", commandId, "progress"),
		progress,
		10,
		{ headers = agentHeaders(token), quiet = true }
	)
end
