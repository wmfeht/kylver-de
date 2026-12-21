--!strict
-- SPDX-License-Identifier: MIT

-- Strict Luau type definitions for `kylver-de` capability-gated workflow / keybind plugins.

export type LayoutValue = boolean | number | string | { LayoutValue } | { [string]: LayoutValue }

export type Direction = "left" | "right" | "up" | "down"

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
	active_layout: string,
	overview_active: boolean,
	defaults: { [string]: boolean | number | string },
}

export type KylverActions = {
	close_focused: () -> ActionSpec,
	focus_next: () -> ActionSpec,
	focus_prev: () -> ActionSpec,
	swap_master: () -> ActionSpec,
	toggle_floating: () -> ActionSpec,
	toggle_launcher: () -> ActionSpec,
	open_settings: (page: string?) -> ActionSpec,
	open_wallpaper_picker: () -> ActionSpec,
	next_wallpaper: () -> ActionSpec,
	open_capture_overlay: (mode: string?) -> ActionSpec,
	toggle_recording: () -> ActionSpec,
	lock_session: () -> ActionSpec,
	quit: () -> ActionSpec,
	resize_focused: (dx: number, dy: number) -> ActionSpec,
	resize_master: (delta: number) -> ActionSpec,
	switch_workspace: (workspace: number) -> ActionSpec,
	move_to_workspace: (workspace: number) -> ActionSpec,
	spawn: (program: string, args: { string }?) -> ActionSpec,
	toggle_overview: () -> ActionSpec,
	stash_focused: () -> ActionSpec,
	focus_direction: (dir: Direction) -> ActionSpec,
	cycle_workspace_layout: () -> ActionSpec,
	move_direction: (dir: Direction) -> ActionSpec,
	toggle_fullscreen: () -> ActionSpec,
	switch_focus_floating_tiling: () -> ActionSpec,
	focus_workspace_delta: (delta: number) -> ActionSpec,
	focus_workspace_previous: () -> ActionSpec,
	layout_command: (command: string, args: { [string]: LayoutValue }?) -> ActionSpec,
	cycle_keyboard_layout: (delta: number?) -> ActionSpec,
	set_keyboard_layout: (index: number) -> ActionSpec,
	audio_volume_step: (delta_pct: number) -> ActionSpec,
	audio_toggle_mute: () -> ActionSpec,
	audio_toggle_mic_mute: () -> ActionSpec,
	media_play_pause: () -> ActionSpec,
	media_play: () -> ActionSpec,
	media_pause: () -> ActionSpec,
	media_next: () -> ActionSpec,
	media_prev: () -> ActionSpec,
	media_stop: () -> ActionSpec,
	brightness_step: (delta_pct: number) -> ActionSpec,
	kbd_brightness_step: (delta_pct: number) -> ActionSpec,
	notifications_toggle_dnd: () -> ActionSpec,
	notifications_dismiss: () -> ActionSpec,
	notifications_dismiss_all: () -> ActionSpec,
	toggle_bar: () -> ActionSpec,
	open_power_menu: () -> ActionSpec,
	open_shell_modal: (modal_id: string, args: { [string]: any }?) -> ActionSpec,
	toggle_hdr_popover: () -> ActionSpec,
	toggle_focused_output_hdr: () -> ActionSpec,
}

export type BindingMeta = {
	id: string?,
	label: string?,
	description: string?,
	category: string?,
	layout: string?,
	overridden: boolean?,
}

export type KylverApi = {
	chord: (action_id: string, default_chord: string) -> string,
	bind: (chord: string, handler: (ctx: WorkflowContext) -> { ActionSpec }?, meta: BindingMeta?) -> (),
	bind_if_unbound: (chord: string, handler: (ctx: WorkflowContext) -> { ActionSpec }?, meta: BindingMeta?) -> (),
	action: KylverActions,
	defaults: { [string]: boolean | number | string },
}

export type WorkflowPlugin = {
	setup: (kylver: KylverApi) -> (),
}
