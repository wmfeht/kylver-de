--!strict
-- SPDX-License-Identifier: MIT

local CALCULATOR_SCORE = -100000

local function trim(value: string): string
	return (string.gsub(value, "^%s*(.-)%s*$", "%1"))
end

local function matches(req: SearchQueryRequest): string?
	if not req.features.enable_calculator then
		return nil
	end
	local trimmed = trim(req.query)
	if trimmed == "" then
		return nil
	end
	if string.sub(trimmed, 1, 1) == "=" then
		return "prefix:="
	end
	if kylver.search.is_calc_expression(trimmed) then
		return "named:calculator.implicit"
	end
	return nil
end

local function query(req: SearchQueryRequest): SearchResponse
	if not req.features.enable_calculator then
		return { rows = {} }
	end
	local trimmed = trim(req.query)
	if trimmed == "" then
		return { rows = {} }
	end
	local eval_input = if req.predicate == "prefix:=" and string.sub(trimmed, 1, 1) ~= "="
		then "=" .. trimmed
		else trimmed
	local eval = kylver.search.eval_calc(eval_input)
	if eval == nil then
		return { rows = {} }
	end

	if eval.ok and eval.display ~= nil and eval.raw_value ~= nil then
		local detail = if eval.is_conversion
			then eval.expression
			else eval.expression .. " ="
		return {
			rows = {
				{
					id = "calc.result",
					kind = "calculator",
					badge = "none",
					icon = "calculator",
					label = eval.display,
					detail = detail,
					path = "Calculator",
					score = CALCULATOR_SCORE,
					section = "calculator",
					action = {
						kind = "copy-text",
						value = eval.raw_value,
						feedback = "Copied " .. eval.raw_value,
					},
				},
			},
		}
	end

	return {
		rows = {
			{
				id = "calc.error",
				kind = "calculator",
				badge = "none",
				icon = "calculator",
				label = eval.error_message or "Invalid expression",
				detail = eval.expression,
				path = eval.error_hint or "",
				score = CALCULATOR_SCORE,
				section = "calculator",
				action = {
					kind = "none",
				},
			},
		},
	}
end

return {
	matches = matches,
	query = query,
}
