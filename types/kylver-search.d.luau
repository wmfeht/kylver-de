--!strict
-- SPDX-License-Identifier: MIT

export type SearchMatchSpan = {
	start: number,
	["end"]: number,
}

export type FzfMatch = {
	score: number,
	ranges: { SearchMatchSpan },
}

export type SearchRowKind =
	"menu"
	| "action"
	| "link"
	| "app"
	| "window"
	| "recent-file"
	| "calculator"
	| "command"

export type SearchRowSection =
	"pinned"
	| "main"
	| "windows"
	| "apps"
	| "recent"
	| "drilldown"
	| "calculator"
	| "command"
	| "extension"

export type SearchAppBadge = "none" | "tui" | "web-app"

export type SearchPowerAction = "lock" | "suspend" | "logout" | "reboot" | "shutdown"

export type SearchBuiltInRoute = "root" | "apps" | "windows" | "recent" | "themes" | "power"

export type SearchAction =
	{
		kind: "launch-app",
		app_id: string,
		exec: string,
		terminal: boolean,
	}
	| {
		kind: "focus-window",
		window_id: number,
	}
	| {
		kind: "open-file",
		path: string,
	}
	| {
		kind: "switch-theme",
		preset: string,
	}
	| {
		kind: "open-modal",
		modal_id: string,
	}
	| {
		kind: "open-settings",
		page: string?,
	}
	| {
		kind: "power-action",
		action: SearchPowerAction,
	}
	| {
		kind: "submenu",
		target: string,
	}
	| {
		kind: "built-in-route",
		route: SearchBuiltInRoute,
	}
	| {
		kind: "copy-text",
		value: string,
		feedback: string,
	}
	| {
		kind: "run-command",
		command: string,
		terminal: boolean,
	}
	| {
		kind: "none",
	}

export type SearchMenuItem = {
	id: string,
	parent: string,
	kind: SearchRowKind,
	badge: SearchAppBadge,
	icon: string,
	app_icon: string,
	icon_path: string?,
	app_id: string,
	label: string,
	original_label: string,
	icon_override: string?,
	color_override: string?,
	title: string,
	target: string,
	path: string,
	parent_path: string,
	description: string,
	child_count: number,
	aliases: { string },
	search_terms: { string },
	order: number,
	pinned: boolean,
	action: SearchAction,
}

export type SearchWindowEntry = {
	window_id: number,
	item_id: string,
	app_id: string,
	title: string,
	label: string,
	detail: string,
	workspace_id: number,
	focused: boolean,
	floating: boolean,
	fullscreen: boolean,
}

export type SearchRecentFile = {
	path: string,
	name: string,
	parent_display: string,
	is_dir: boolean,
	modified_unix: number,
	detail: string,
}

export type SearchIndexedFile = {
	path: string,
	name: string,
	parent_display: string,
	is_dir: boolean,
	score: number,
	match_ranges: { SearchMatchSpan },
	detail_match_ranges: { SearchMatchSpan },
}

export type SearchCalcEval = {
	ok: boolean,
	display: string?,
	raw_value: string?,
	expression: string,
	is_conversion: boolean,
	error_message: string?,
	error_hint: string?,
}

export type SearchCommandHistoryEntry = {
	command: string,
	terminal: boolean,
	run_count: number,
	last_used_unix: number,
}

export type SearchFeatures = {
	show_open_windows: boolean,
	enable_calculator: boolean,
	enable_command_runner: boolean,
	max_recent: number,
}

export type SearchQueryRequest = {
	query: string,
	raw_query: string,
	scope: string,
	generation: number,
	limit: number,
	predicate: string?,
	now_unix: number,
	features: SearchFeatures,
	settings: { [string]: any },
}

export type SearchResultRow = {
	id: string,
	kind: SearchRowKind?,
	badge: SearchAppBadge?,
	icon: string?,
	app_icon: string?,
	icon_path: string?,
	app_id: string?,
	label: string,
	original_label: string?,
	icon_override: string?,
	color_override: string?,
	target: string?,
	detail: string?,
	path: string?,
	child_count: number?,
	pinned: boolean?,
	score: number,
	section: SearchRowSection?,
	match_ranges: { SearchMatchSpan }?,
	detail_match_ranges: { SearchMatchSpan }?,
	last_launched: number?,
	action: SearchAction,
}

export type SearchResponse = {
	rows: { SearchResultRow },
	dynamic_predicate: string?,
}

export type SearchProviderModule = {
	query: (req: SearchQueryRequest) -> SearchResponse | { SearchResultRow },
	matches: ((req: SearchQueryRequest) -> string?)?,
}

export type KylverSearchApi = {
	fzf_score: (query: string, text: string) -> FzfMatch?,
	normalize_phrase: (value: string) -> string,
	searchable_token: (value: string) -> string,
	relative_time: (unix_ts: number, now_unix: number) -> string,
	frecency_boost: (app_id: string, now_unix: number) -> number,
	last_launched: (app_id: string) -> number?,
	apps: () -> { SearchMenuItem },
	menu_items: (scope: string) -> { SearchMenuItem },
	windows: () -> { SearchWindowEntry },
	recent_files: () -> { SearchRecentFile },
	search_files: (query: string, limit: number) -> { SearchIndexedFile },
	is_calc_expression: (query: string) -> boolean,
	eval_calc: (query: string) -> SearchCalcEval?,
	parse_command: (query: string) -> string?,
	command_history: () -> { SearchCommandHistoryEntry },
	path_executables: (prefix: string, limit: number) -> { string },
}

export type KylverGlobal = {
	search: KylverSearchApi,
}

declare kylver: KylverGlobal
