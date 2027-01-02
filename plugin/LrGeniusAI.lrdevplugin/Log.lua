-- The plug-in's log, `log:` everywhere else: LrLogger with a switch in front.
--
-- `error`, `warn` and `info` are always written. `info` is for what the user
-- would recognise: a run that started or finished, the service starting. Steps,
-- timings and dumped data are `trace`, which is written only while "Detailed
-- log" is ticked in the Plug-in Manager.

local Log = {}

-- @param sink table What writes the lines (an LrLogger).
-- @param isDetailed function Whether trace lines are wanted right now.
-- @return table The logger.
function Log.new(sink, isDetailed)
	local logger = {}

	for _, level in ipairs({ "error", "warn", "info" }) do
		logger[level] = function(_, message)
			sink[level](sink, tostring(message))
		end
	end

	--- For work that only serves a trace line.
	function logger.isDetailed()
		return isDetailed() == true
	end

	-- @param message string|function A function is called only when the line is
	--   written; use one when building the text is work (Util.dumpTable).
	function logger.trace(_, message)
		if not logger.isDetailed() then
			return
		end
		if type(message) == "function" then
			-- Describing something for the log must never break what it describes.
			local ok, text = LrTasks.pcall(message)
			message = ok and text or ("(could not be described: " .. tostring(text) .. ")")
		end
		sink:trace(tostring(message))
	end

	return logger
end

return Log
