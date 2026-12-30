-- Faces and people.
-- Part of SearchIndexAPI; the request code it uses is in APISearchIndex.lua.

-- Run face clustering to group similar faces into persons.
-- @param distanceThreshold number Optional cosine distance; default 0.5. Use 0.45 if over-merge; 0.55-0.65 if same person split.
-- @return table|nil { status, person_count, face_count, updated } or nil, err
function SearchIndexAPI.clusterFaces(distanceThreshold)
	local url = SearchIndexAPI.url("FACES_CLUSTER")
	local body = {}
	if distanceThreshold and type(distanceThreshold) == "number" then
		body.distance_threshold = distanceThreshold
	end
	local result, err = SearchIndexAPI._request("POST", url, body)
	if err then
		log:error("clusterFaces failed: " .. err)
		return nil, err
	end
	return result
end

---
-- Get list of all persons (face clusters) with name, face_count, photo_count (no thumbnails).
-- @return table|nil { status, persons = { { person_id, name, face_count, photo_count }, ... } } or nil, err
function SearchIndexAPI.getPersons()
	local url = SearchIndexAPI.url("FACES_PERSONS")
	local result, err = SearchIndexAPI._request("GET", url)
	if err then
		log:error("getPersons failed: " .. err)
		return nil, err
	end
	return result
end

---
-- Get base64 JPEG thumbnail for one person (lazy load). GET /faces/persons/<id>/thumbnail
-- @return table|nil { status, person_id, thumbnail } or nil, err
function SearchIndexAPI.getPersonThumbnail(personId)
	if not personId or personId == "" then
		return nil, "person_id required"
	end
	local url = SearchIndexAPI.url("FACES_PERSON_PHOTOS", personId, "thumbnail")
	local result, err = SearchIndexAPI._request("GET", url)
	if err then
		log:error("getPersonThumbnail failed: " .. err)
		return nil, err
	end
	return result
end

---
-- Set display name for a person.
--
-- Naming also confirms the person: the backend pins every one of its faces so
-- the next clustering run keeps them together. It reports how many in
-- `confirmed`, and if the name saved but the pinning did not, it says so in
-- `warnings` — hence the whole response comes back, so a caller can show them.
--
-- @param personId string e.g. "person_0"
-- @param name string Display name (empty to clear)
-- @return boolean ok
-- @return table|string responseOrError { status, person_id, name, confirmed, warnings }
function SearchIndexAPI.setPersonName(personId, name)
	if not personId or personId == "" then
		return false, "person_id required"
	end
	local url = SearchIndexAPI.url("FACES_PERSON_PHOTOS", personId)
	local result, err = SearchIndexAPI._request("PUT", url, { name = name or "" })
	if err then
		log:error("setPersonName failed: " .. err)
		return false, err
	end
	return true, result or {}
end

---
-- The query string asking for only some of a person's photos.
-- @param options table|nil eyes_open, smiling, looking_at_camera (booleans), best (a count)
-- @return string "" when it asks nothing, else starting with "?"
function SearchIndexAPI.personPhotosQuery(options)
	options = options or {}
	local parts = {}
	for _, key in ipairs({ "eyes_open", "smiling", "looking_at_camera" }) do
		if options[key] == true then
			parts[#parts + 1] = key .. "=true"
		end
	end
	if type(options.best) == "number" and options.best > 0 then
		parts[#parts + 1] = "sort=best"
		-- `rankOnly`: all of them in that order, for a caller that still has to
		-- drop some before it can count to `best`.
		if not options.rankOnly then
			parts[#parts + 1] = string.format("limit=%d", options.best)
		end
	end
	if #parts == 0 then
		return ""
	end
	return "?" .. table.concat(parts, "&")
end

---
-- Get photo UUIDs that contain this person.
-- @param personId string e.g. "person_0"
-- @param options table|nil see personPhotosQuery
-- @return table|nil { status, person_id, photo_uuids, not_judged, warnings } or nil, err
function SearchIndexAPI.getPhotosForPerson(personId, options)
	if not personId or personId == "" then
		return nil, "person_id required"
	end
	local url = SearchIndexAPI.url("FACES_PERSON_PHOTOS", personId, "photos")
		.. SearchIndexAPI.personPhotosQuery(options)
	local result, err = SearchIndexAPI._request("GET", url, {})
	if err then
		log:error("getPhotosForPerson failed: " .. err)
		return nil, err
	end
	return result
end

---
-- Detect all faces in an image (base64). Returns list of { thumbnail, index } for selection.
-- @param imageBase64 string Base64-encoded image
-- @return table|nil { status, faces = [ { thumbnail, index }, ... ] } or nil, err
function SearchIndexAPI.detectFacesInImage(imageBase64)
	if not imageBase64 or imageBase64 == "" then
		return nil, "image (base64) required"
	end
	local url = SearchIndexAPI.url("FACES_DETECT")
	local result, err = SearchIndexAPI._request("POST", url, { image = imageBase64 })
	if err then
		log:error("detectFacesInImage failed: " .. err)
		return nil, err
	end
	return result
end

---
-- Find indexed faces similar to the selected face in the image.
-- @param imageBase64 string Base64-encoded image
-- @param faceIndex number 0-based index of the face to use (default 0)
-- @param nResults number Max results (default 500 for full cluster)
-- @return table|nil { status, results = [ { face_id, photo_uuid, thumbnail, person_id, distance }, ... ] } or nil, err
function SearchIndexAPI.queryFacesByImage(imageBase64, faceIndex, nResults)
	if not imageBase64 or imageBase64 == "" then
		return nil, "image (base64) required"
	end
	local url = SearchIndexAPI.url("FACES_QUERY")
	local body = { image = imageBase64 }
	if faceIndex ~= nil and type(faceIndex) == "number" then
		body.face_index = faceIndex
	end
	if nResults ~= nil and type(nResults) == "number" then
		body.n_results = nResults
	end
	local result, err = SearchIndexAPI._request("POST", url, body)
	if err then
		log:error("queryFacesByImage failed: " .. err)
		return nil, err
	end
	return result
end

function SearchIndexAPI.saveThumbnail(uuid, faceIndex, base64Data)
	local tempDir = LrPathUtils.getStandardFilePath("temp")
	local tempFile = LrPathUtils.child(tempDir, uuid .. "_" .. faceIndex .. ".jpg")
	local f = io.open(tempFile, "wb")
	if f then
		f:write(LrStringUtils.decodeBase64(base64Data))
		f:close()
		log:trace("Saved face thumbnail to: " .. tempFile)
		return tempFile
	end
	return nil
end
