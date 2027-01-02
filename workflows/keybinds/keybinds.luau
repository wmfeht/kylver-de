--!strict
-- SPDX-License-Identifier: MIT

type LayoutValue = boolean | number | string | { LayoutValue } | { [string]: LayoutValue }
type Direction = "left" | "right" | "up" | "down"

type ActionSpec = {
	type: string,
	[string]: any,
}

type WorkflowContext = {
	terminal: string,
	focused_id: number?,
	window_count: number,
	master_ratio: number,
	focused_floating: boolean,
	active_layout: string,
	overview_active: boolean,
	defaults: { [string]: boolean | number | string },
}

type KylverActions = {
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
	minimize_focused: () -> ActionSpec,
	restore_last_minimized: () -> ActionSpec,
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

type BindingMeta = {
	id: string?,
	label: string?,
	description: string?,
	category: string?,
	layout: string?,
	overridden: boolean?,
}

type KylverApi = {
	chord: (action_id: string, default_chord: string) -> string,
	bind: (chord: string, handler: (ctx: WorkflowContext) -> { ActionSpec }?, meta: BindingMeta?) -> (),
	bind_if_unbound: (chord: string, handler: (ctx: WorkflowContext) -> { ActionSpec }?, meta: BindingMeta?) -> (),
	action: KylverActions,
	defaults: { [string]: boolean | number | string },
}

type Handler = (ctx: WorkflowContext) -> { ActionSpec }?
local SCROLL_LAYOUT_ID = "kylver.scroll"

local function is_scroll(ctx: WorkflowContext): boolean
	return ctx.active_layout == SCROLL_LAYOUT_ID
end

local Keybinds = {}

function Keybinds.setup(kylver: KylverApi)
	local raw_step = kylver.defaults.resize_step_px
	local step: number = if type(raw_step) == "number" then raw_step else 64

	-- Explicit overrides replace the primary shortcut and its aliases on every layout.
	local function bind_defaults(id: string, chords: { string }, handler: Handler)
		local override = kylver.chord(id, "")
		if override ~= "" then
			kylver.bind(override, handler, { id = id, overridden = if #chords > 1 then true else nil })
			return
		end
		for _, chord in chords do
			kylver.bind_if_unbound(chord, handler, { id = id, overridden = false })
		end
	end

	local function bind_scroll_cmd(
		chord: string,
		command: string,
		label: string,
		description: string,
		args: { [string]: LayoutValue }?
	)
		kylver.bind_if_unbound(chord, function(ctx)
			if is_scroll(ctx) then
				return { kylver.action.layout_command(command, args) }
			end
			return nil
		end, {
			id = "scroll." .. command,
			label = label,
			description = description,
			category = "Windows & Layout",
			layout = SCROLL_LAYOUT_ID,
		})
	end

	-- Window lifecycle & global overview
	bind_defaults("window_close", { "Mod+W", "Mod+Q" }, function(_ctx)
		return { kylver.action.close_focused() }
	end)
	bind_defaults("overview_toggle", { "Mod+O" }, function(_ctx)
		return { kylver.action.toggle_overview() }
	end)
	bind_defaults("window_minimize", { "Mod+M" }, function(_ctx)
		return { kylver.action.minimize_focused() }
	end)
	bind_defaults("window_restore_last_minimized", { "Mod+Shift+M" }, function(_ctx)
		return { kylver.action.restore_last_minimized() }
	end)
	bind_defaults("window_stash_toggle", { "Mod+S" }, function(_ctx)
		return { kylver.action.stash_focused() }
	end)

	-- Application launcher (Rune Start Menu)
	bind_defaults("launcher_toggle", { "Mod+Space" }, function(_ctx)
		return { kylver.action.toggle_launcher() }
	end)

	-- Wallpaper switcher modal and quick cycle
	bind_defaults("wallpaper_picker", { "Mod+Shift+W" }, function(_ctx)
		return { kylver.action.open_wallpaper_picker() }
	end)
	bind_defaults("wallpaper_next", { "Mod+Ctrl+Space" }, function(_ctx)
		return { kylver.action.next_wallpaper() }
	end)

	-- Screen & video capture overlay and quick recording toggle
	bind_defaults("capture_screenshot", { "Print" }, function(_ctx)
		return { kylver.action.open_capture_overlay("screenshot") }
	end)
	bind_defaults("capture_screenshot_alt", { "Mod+Shift+S" }, function(_ctx)
		return { kylver.action.open_capture_overlay("screenshot") }
	end)
	bind_defaults("capture_record_toggle", { "Mod+Shift+R" }, function(_ctx)
		return { kylver.action.toggle_recording() }
	end)

	-- Terminal & settings launchers (emit Effect::SpawnProcess)
	bind_defaults("terminal_open", { "Mod+Return" }, function(ctx)
		return { kylver.action.spawn(ctx.terminal) }
	end)
	bind_defaults("settings_open", { "Mod+Comma" }, function(_ctx)
		return { kylver.action.open_settings() }
	end)

	local function direction(arrow: string, vim: string, dir: Direction)
		local function focus(_ctx: WorkflowContext)
			return { kylver.action.focus_direction(dir) }
		end
		local function move(_ctx: WorkflowContext)
			return { kylver.action.move_direction(dir) }
		end
		bind_defaults("window_focus_" .. dir, { "Mod+" .. arrow }, focus)
		bind_defaults("window_move_" .. dir, { "Mod+Shift+" .. arrow, "Mod+Ctrl+" .. vim }, move)
	end
	direction("Left", "H", "left")
	direction("Right", "L", "right")
	direction("Down", "J", "down")
	direction("Up", "K", "up")

	bind_defaults("workspace_cycle_layout", { "Mod+L", "XF86Display" }, function(_ctx)
		return { kylver.action.cycle_workspace_layout() }
	end)

	local function resize(axis: string, key: string, vim: string, dx: number, dy: number)
		local function adjust(_ctx: WorkflowContext)
			return { kylver.action.resize_focused(dx, dy) }
		end
		local id = "window_resize_" .. axis
		bind_defaults(id, { "Mod+" .. key, "Mod+Shift+" .. vim }, adjust)
		bind_defaults(id .. "_large", { "Mod+Ctrl+" .. key }, function(_ctx)
			return { kylver.action.resize_focused(dx * 3, dy * 3) }
		end)
	end
	resize("width_down", "Minus", "H", -step, 0)
	resize("width_up", "Equal", "L", step, 0)
	resize("height_down", "Shift+Minus", "K", 0, -step)
	resize("height_up", "Shift+Equal", "J", 0, step)

	-- Column operations use keys that are free on the other layouts.
	bind_scroll_cmd("Mod+Home", "focus_column_first", "Focus First Column", "Scroll focus to the first column.")
	bind_scroll_cmd("Mod+End", "focus_column_last", "Focus Last Column", "Scroll focus to the last column.")
	bind_scroll_cmd("Mod+Ctrl+Home", "move_column_to_first", "Move Column First", "Move the focused column to the start of the strip.")
	bind_scroll_cmd("Mod+Ctrl+End", "move_column_to_last", "Move Column Last", "Move the focused column to the end of the strip.")
	bind_scroll_cmd("Mod+BracketLeft", "consume_or_expel_left", "Consume / Expel Left", "Merge into or expel the window to the left column.")
	bind_scroll_cmd("Mod+BracketRight", "consume_or_expel_right", "Consume / Expel Right", "Merge into or expel the window to the right column.")
	bind_scroll_cmd("Mod+R", "switch_preset_column_width", "Cycle Column Width", "Cycle the focused column through preset widths.")
	bind_scroll_cmd("Mod+Ctrl+R", "reset_window_height", "Reset Window Height", "Reset the focused window height to automatic sizing.")
	bind_scroll_cmd("Mod+Ctrl+Shift+R", "switch_preset_window_height", "Cycle Window Height", "Cycle the focused window through preset heights.")
	bind_scroll_cmd("Mod+Ctrl+F", "expand_column_to_available_width", "Expand Column Width", "Expand the focused column to fill remaining viewport width.")
	bind_scroll_cmd("Mod+Shift+C", "center_column", "Center Column", "Center the focused column in the viewport.")
	bind_scroll_cmd("Mod+Ctrl+C", "center_visible_columns", "Center Visible Columns", "Center all visible columns in the viewport.")
	bind_scroll_cmd("Mod+G", "toggle_column_tabbed_display", "Toggle Tabbed Column", "Toggle tabbed display mode for the focused column.")
	bind_scroll_cmd("Mod+Ctrl+M", "maximize_column", "Maximize Column", "Maximize the focused column to fill the workspace.")

	-- Focus, master promotion, fullscreen, floating, and session exit
	bind_defaults("window_focus_next", { "Mod+BackSpace" }, function(_ctx)
		return { kylver.action.focus_next() }
	end)
	bind_defaults("window_focus_prev", { "Mod+Shift+BackSpace" }, function(_ctx)
		return { kylver.action.focus_prev() }
	end)
	bind_defaults("window_swap_master", { "Mod+Shift+Return" }, function(_ctx)
		return { kylver.action.swap_master() }
	end)
	bind_defaults("window_toggle_float", { "Mod+T" }, function(_ctx)
		return { kylver.action.toggle_floating() }
	end)
	bind_defaults("window_toggle_fullscreen", { "Mod+F", "Mod+Shift+F" }, function(_ctx)
		return { kylver.action.toggle_fullscreen() }
	end)
	bind_defaults("window_switch_float_tile", { "Mod+Ctrl+V" }, function(_ctx)
		return { kylver.action.switch_focus_floating_tiling() }
	end)

	-- Relative workspace navigation (XKB canonical `Prior`/`Next` for PageUp/PageDown, plus aliases)
	local function focus_ws_prev(_ctx: WorkflowContext)
		return { kylver.action.focus_workspace_delta(-1) }
	end
	local function focus_ws_next(_ctx: WorkflowContext)
		return { kylver.action.focus_workspace_delta(1) }
	end
	bind_defaults("workspace_prev", { "Mod+Ctrl+Tab", "Mod+Grave" }, function(_ctx)
		return { kylver.action.focus_workspace_previous() }
	end)
	bind_defaults("workspace_up", { "Mod+Shift+Tab", "Mod+Prior", "Mod+Page_Up", "Mod+U" }, focus_ws_prev)
	bind_defaults("workspace_down", { "Mod+Tab", "Mod+Next", "Mod+Page_Down", "Mod+I" }, focus_ws_next)

	-- Move entire column between workspaces on `kylver.scroll`
	bind_scroll_cmd("Mod+Ctrl+Prior", "move_column_to_workspace", "Move Column Up", "Move the focused column to the previous workspace.", { target = "up" })
	bind_scroll_cmd("Mod+Ctrl+Page_Up", "move_column_to_workspace", "Move Column Up", "Move the focused column to the previous workspace.", { target = "up" })
	bind_scroll_cmd("Mod+Ctrl+Next", "move_column_to_workspace", "Move Column Down", "Move the focused column to the next workspace.", { target = "down" })
	bind_scroll_cmd("Mod+Ctrl+Page_Down", "move_column_to_workspace", "Move Column Down", "Move the focused column to the next workspace.", { target = "down" })

	for ws = 1, 10 do
		local digit = tostring(ws % 10)
		kylver.bind_if_unbound("Mod+" .. digit, function(_ctx)
			return { kylver.action.switch_workspace(ws) }
		end, {
			id = "workspace_switch_" .. tostring(ws),
			label = "Switch to Workspace " .. tostring(ws),
			description = "Activate workspace " .. tostring(ws) .. ".",
			category = "Workspaces & Session",
		})
		kylver.bind_if_unbound("Mod+Shift+" .. digit, function(_ctx)
			return { kylver.action.move_to_workspace(ws) }
		end, {
			id = "workspace_move_" .. tostring(ws),
			label = "Move Window to Workspace " .. tostring(ws),
			description = "Move the focused window to workspace " .. tostring(ws) .. ".",
			category = "Workspaces & Session",
		})
		bind_scroll_cmd(
			"Mod+Ctrl+" .. digit,
			"move_column_to_workspace",
			"Move Column to Workspace " .. tostring(ws),
			"Move the focused column to workspace " .. tostring(ws) .. ".",
			{ target = ws }
		)
	end

	-- Hardware audio, MPRIS2 media transport, and display/keyboard backlight keys
	bind_defaults("audio_volume_up", { "XF86AudioRaiseVolume" }, function(_ctx)
		return { kylver.action.audio_volume_step(5) }
	end)
	bind_defaults("audio_volume_down", { "XF86AudioLowerVolume" }, function(_ctx)
		return { kylver.action.audio_volume_step(-5) }
	end)
	bind_defaults("audio_mute_toggle", { "XF86AudioMute" }, function(_ctx)
		return { kylver.action.audio_toggle_mute() }
	end)
	bind_defaults("audio_mic_mute_toggle", { "XF86AudioMicMute" }, function(_ctx)
		return { kylver.action.audio_toggle_mic_mute() }
	end)
	bind_defaults("media_play_pause", { "XF86AudioPlay" }, function(_ctx)
		return { kylver.action.media_play_pause() }
	end)
	bind_defaults("media_pause", { "XF86AudioPause" }, function(_ctx)
		return { kylver.action.media_pause() }
	end)
	bind_defaults("media_next", { "XF86AudioNext" }, function(_ctx)
		return { kylver.action.media_next() }
	end)
	bind_defaults("media_prev", { "XF86AudioPrev" }, function(_ctx)
		return { kylver.action.media_prev() }
	end)
	kylver.bind_if_unbound("XF86AudioStop", function(_ctx)
		return { kylver.action.media_stop() }
	end, {
		id = "media_stop",
		label = "Media Stop",
		description = "Stop playback on the active MPRIS2 media player.",
		category = "Hardware & Media",
	})
	bind_defaults("brightness_up", { "XF86MonBrightnessUp" }, function(_ctx)
		return { kylver.action.brightness_step(5) }
	end)
	bind_defaults("brightness_down", { "XF86MonBrightnessDown" }, function(_ctx)
		return { kylver.action.brightness_step(-5) }
	end)
	bind_defaults("kbd_brightness_up", { "XF86KbdBrightnessUp" }, function(_ctx)
		return { kylver.action.kbd_brightness_step(5) }
	end)
	bind_defaults("kbd_brightness_down", { "XF86KbdBrightnessDown" }, function(_ctx)
		return { kylver.action.kbd_brightness_step(-5) }
	end)

	-- System overlays, notifications, power menu, bar toggle, and keybind cheatsheet
	bind_defaults("clipboard_open", { "Mod+Shift+V" }, function(_ctx)
		return { kylver.action.open_shell_modal("kylver.clipboard") }
	end)
	bind_defaults("emoji_picker", { "Mod+Period" }, function(_ctx)
		return { kylver.action.open_shell_modal("kylver.emoji") }
	end)
	bind_defaults("theme_picker", { "Mod+Shift+T" }, function(_ctx)
		return { kylver.action.open_shell_modal("kylver.theme-picker") }
	end)
	bind_defaults("notifications_dnd_toggle", { "Mod+Shift+N" }, function(_ctx)
		return { kylver.action.notifications_toggle_dnd() }
	end)
	bind_defaults("notifications_dismiss", { "Mod+Ctrl+N" }, function(_ctx)
		return { kylver.action.notifications_dismiss() }
	end)
	bind_defaults("power_menu", { "Mod+Shift+P" }, function(_ctx)
		return { kylver.action.open_power_menu() }
	end)
	bind_defaults("bar_toggle", { "Mod+Shift+B" }, function(_ctx)
		return { kylver.action.toggle_bar() }
	end)
	bind_defaults("keybinds_cheatsheet", { "Mod+Slash" }, function(_ctx)
		return { kylver.action.open_shell_modal("menu.keybindings") }
	end)
	bind_defaults("hdr_popover_toggle", { "Mod+H" }, function(_ctx)
		return { kylver.action.toggle_hdr_popover() }
	end)
	bind_defaults("hdr_output_toggle", { "Mod+Ctrl+Shift+H" }, function(_ctx)
		return { kylver.action.toggle_focused_output_hdr() }
	end)

	-- Session lock and logout/quit
	bind_defaults("session_lock", { "Mod+Escape" }, function(_ctx)
		return { kylver.action.lock_session() }
	end)
	bind_defaults("session_lock_hw", { "XF86ScreenSaver" }, function(_ctx)
		return { kylver.action.lock_session() }
	end)
	bind_defaults("session_quit", { "Mod+Shift+E" }, function(ctx)
		if ctx.defaults.confirm_session_quit == false then
			return { kylver.action.quit() }
		end
		return { kylver.action.open_shell_modal("menu.confirm", { action = "logout" }) }
	end)
end

return Keybinds
