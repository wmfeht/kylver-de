-- Strict Luau type definitions for `kylver-de` capability-gated workflow / keybind plugins.

export type ActionSpec = {
	type: string,
	[string]: any,
}

export type WorkflowContext = {
	terminal: string,
	focused_id: number?,
	window_count: number,
	master_ratio: number,
	focused_floating: boolean,
	defaults: { [string]: boolean | number | string },
}

export type KylverActions = {
	close_focused: () -> ActionSpec,
	focus_next: () -> ActionSpec,
	focus_prev: () -> ActionSpec,
	swap_master: () -> ActionSpec,
	toggle_floating: () -> ActionSpec,
	toggle_launcher: () -> ActionSpec,
	quit: () -> ActionSpec,
	resize_focused: (dx: number, dy: number) -> ActionSpec,
	resize_master: (delta: number) -> ActionSpec,
	switch_workspace: (workspace: number) -> ActionSpec,
	move_to_workspace: (workspace: number) -> ActionSpec,
	spawn: (program: string, args: { string }?) -> ActionSpec,
}

export type KylverApi = {
	bind: (chord: string, handler: (ctx: WorkflowContext) -> { ActionSpec }?) -> (),
	action: KylverActions,
	defaults: { [string]: boolean | number | string },
}

export type WorkflowPlugin = {
	setup: (kylver: KylverApi) -> (),
}
