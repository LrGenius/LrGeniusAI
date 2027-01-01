-- Unit tests for getting a new installation ready: when the setup wizard opens
-- by itself, and which model its one-click download picks.
--
-- Run from the repo root with:  busted

_G.Util = require("Util")
local LocalModelCatalog = require("LocalModelCatalog")
require("OnboardingWizard")

describe("OnboardingWizard.isFirstRun", function()
	it("is true only where nothing was set up yet", function()
		assert.is_true(OnboardingWizard.isFirstRun({}))
		assert.is_true(OnboardingWizard.isFirstRun({ modelKey = "" }))
		assert.is_false(OnboardingWizard.isFirstRun({ onboardingCompleted = true }))
		assert.is_false(OnboardingWizard.isFirstRun({ onboardingOffered = true }))
		assert.is_false(OnboardingWizard.isFirstRun({ modelKey = "ollama::gemma3" }))
	end)
end)

describe("LocalModelCatalog.recommendedDownload", function()
	local small = { id = "small", label = "Small (testing only)" }
	local best = { id = "best", label = "Gemma 4 E4B (Recommended)" }

	it("picks the recommended model of the backend's engine", function()
		assert.are.equal(
			best,
			(LocalModelCatalog.recommendedDownload({ supported = true, downloadable = { small, best } }, "llm"))
		)
		assert.are.equal(
			best,
			(
				LocalModelCatalog.recommendedDownload(
					{ supported = false, mlx = { supported = true, downloadable = { small, best } } },
					"mlx"
				)
			)
		)
	end)

	it("downloads nothing when a model is installed, and names it", function()
		local entry, installed = LocalModelCatalog.recommendedDownload(
			{ supported = true, installed = { { name = "mine.gguf" } }, downloadable = { best } },
			"llm"
		)
		assert.is_nil(entry)
		assert.are.equal("mine.gguf", installed)
	end)

	it("has nothing to offer without an engine or a catalog", function()
		assert.is_nil(LocalModelCatalog.recommendedDownload({ supported = false, downloadable = { best } }, "llm"))
		assert.is_nil(LocalModelCatalog.recommendedDownload({ supported = true }, "mlx"))
		assert.is_nil(LocalModelCatalog.recommendedDownload(nil, "llm"))
	end)
end)

describe("LocalModelCatalog.useIfNoneChosen", function()
	local saved
	before_each(function()
		saved = { prefs.modelKey, prefs.ai }
		prefs.modelKey, prefs.ai = nil, nil
	end)
	after_each(function()
		prefs.modelKey, prefs.ai = saved[1], saved[2]
	end)

	it("selects the model on a new installation", function()
		assert.is_true(LocalModelCatalog.useIfNoneChosen("mlx", "gemma"))
		assert.are.equal("mlx::gemma", prefs.modelKey)
		prefs.modelKey = nil
		assert.is_true(LocalModelCatalog.useIfNoneChosen("llm", "gemma.gguf"))
		assert.are.equal("llamacpp::gemma.gguf", prefs.modelKey)
	end)

	it("never replaces the user's choice", function()
		prefs.modelKey = "openai::gpt"
		assert.is_false(LocalModelCatalog.useIfNoneChosen("mlx", "gemma"))
		assert.are.equal("openai::gpt", prefs.modelKey)
	end)
end)

describe("Util.savingHint", function()
	it("says what happens to photos that already have AI data", function()
		assert.truthy(Util.savingHint({}):find("only what is missing", 1, true))
		assert.truthy(Util.savingHint({ regenerateMetadata = true }):find("created again", 1, true))
		assert.truthy(
			Util.savingHint({ saveDataToCatalog = false, regenerateMetadata = true })
				:find("no texts are written", 1, true)
		)
	end)
end)
