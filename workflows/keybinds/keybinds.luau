--!strict

-- Default `kylver.keybinds` workflow plugin.
-- Binds compositor key chords to pure declarative actions routed through `kylver-core`'s Elm
-- reducer (`(State, Action) -> (DesiredState, Effects[])`).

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
	focus_direction: (dir: Direction) -> ActionSpec,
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
}

type KylverApi = {
	chord: (action_id: string, default_chord: string) -> string,
	bind: (chord: string, handler: (ctx: WorkflowContext) -> { ActionSpec }?) -> (),
	bind_if_unbound: (chord: string, handler: (ctx: WorkflowContext) -> { ActionSpec }?) -> (),
	action: KylverActions,
	defaults: { [string]: boolean | number | string },
}

local SCROLL_LAYOUT_ID = "kylver.scroll"

local function is_scroll(ctx: WorkflowContext): boolean
	return ctx.active_layout == SCROLL_LAYOUT_ID
end

local Keybinds = {}

function Keybinds.setup(kylver: KylverApi)
	local raw_step = kylver.defaults.resize_step_px
	local step: number = if type(raw_step) == "number" then raw_step else 64

	local function bind_scroll_cmd(
		chord: string,
		command: string,
		args: { [string]: LayoutValue }?
	)
		kylver.bind_if_unbound(chord, function(ctx)
			if is_scroll(ctx) then
				return { kylver.action.layout_command(command, args) }
			end
			return nil
		end)
	end

	-- Window lifecycle & global overview
	kylver.bind(kylver.chord("window_close", "Mod+W"), function(_ctx)
		return { kylver.action.close_focused() }
	end)
	kylver.bind(kylver.chord("overview_toggle", "Mod+O"), function(_ctx)
		return { kylver.action.toggle_overview() }
	end)
	kylver.bind(kylver.chord("window_stash_toggle", "Mod+S"), function(_ctx)
		return { kylver.action.stash_focused() }
	end)

	-- Application launcher (Rune Start Menu)
	kylver.bind(kylver.chord("launcher_toggle", "Mod+Space"), function(_ctx)
		return { kylver.action.toggle_launcher() }
	end)

	-- Wallpaper switcher modal and quick cycle
	kylver.bind(kylver.chord("wallpaper_picker", "Mod+Shift+W"), function(_ctx)
		return { kylver.action.open_wallpaper_picker() }
	end)
	kylver.bind(kylver.chord("wallpaper_next", "Mod+Ctrl+Space"), function(_ctx)
		return { kylver.action.next_wallpaper() }
	end)

	-- Screen & video capture overlay and quick recording toggle
	kylver.bind(kylver.chord("capture_screenshot", "Print"), function(_ctx)
		return { kylver.action.open_capture_overlay("screenshot") }
	end)
	kylver.bind(kylver.chord("capture_screenshot_alt", "Mod+Shift+S"), function(_ctx)
		return { kylver.action.open_capture_overlay("screenshot") }
	end)
	kylver.bind(kylver.chord("capture_record_toggle", "Mod+Shift+R"), function(_ctx)
		return { kylver.action.toggle_recording() }
	end)

	-- Terminal & settings launchers (emit Effect::SpawnProcess)
	kylver.bind(kylver.chord("terminal_open", "Mod+Return"), function(ctx)
		return { kylver.action.spawn(ctx.terminal) }
	end)
	kylver.bind(kylver.chord("settings_open", "Mod+Comma"), function(_ctx)
		return { kylver.action.open_settings() }
	end)

	-- Arrow keys: spatial focus on `kylver.scroll`, incremental resize on other layouts
	kylver.bind_if_unbound("Mod+Left", function(ctx)
		if is_scroll(ctx) then
			return { kylver.action.focus_direction("left") }
		end
		return { kylver.action.resize_focused(-step, 0) }
	end)
	kylver.bind_if_unbound("Mod+Right", function(ctx)
		if is_scroll(ctx) then
			return { kylver.action.focus_direction("right") }
		end
		return { kylver.action.resize_focused(step, 0) }
	end)
	kylver.bind_if_unbound("Mod+Up", function(ctx)
		if is_scroll(ctx) then
			return { kylver.action.focus_direction("up") }
		end
		return { kylver.action.resize_focused(0, -step) }
	end)
	kylver.bind_if_unbound("Mod+Down", function(ctx)
		if is_scroll(ctx) then
			return { kylver.action.focus_direction("down") }
		end
		return { kylver.action.resize_focused(0, step) }
	end)

	-- Vim-style directional focus (spatial on `kylver.scroll`, cycle fallback elsewhere)
	kylver.bind_if_unbound("Mod+H", function(_ctx)
		return { kylver.action.focus_direction("left") }
	end)
	kylver.bind_if_unbound("Mod+L", function(_ctx)
		return { kylver.action.focus_direction("right") }
	end)
	kylver.bind_if_unbound("Mod+J", function(_ctx)
		return { kylver.action.focus_direction("down") }
	end)
	kylver.bind_if_unbound("Mod+K", function(_ctx)
		return { kylver.action.focus_direction("up") }
	end)

	-- Directional window/column movement (Mod+Ctrl+HJKL and Mod+Ctrl+Arrows)
	kylver.bind_if_unbound("Mod+Ctrl+H", function(_ctx)
		return { kylver.action.move_direction("left") }
	end)
	kylver.bind_if_unbound("Mod+Ctrl+L", function(_ctx)
		return { kylver.action.move_direction("right") }
	end)
	kylver.bind_if_unbound("Mod+Ctrl+J", function(_ctx)
		return { kylver.action.move_direction("down") }
	end)
	kylver.bind_if_unbound("Mod+Ctrl+K", function(_ctx)
		return { kylver.action.move_direction("up") }
	end)
	kylver.bind_if_unbound("Mod+Ctrl+Left", function(_ctx)
		return { kylver.action.move_direction("left") }
	end)
	kylver.bind_if_unbound("Mod+Ctrl+Right", function(_ctx)
		return { kylver.action.move_direction("right") }
	end)
	kylver.bind_if_unbound("Mod+Ctrl+Down", function(_ctx)
		return { kylver.action.move_direction("down") }
	end)
	kylver.bind_if_unbound("Mod+Ctrl+Up", function(_ctx)
		return { kylver.action.move_direction("up") }
	end)

	-- Vim-style resize aliases (Mod+Shift+H/J/K/L)
	kylver.bind_if_unbound("Mod+Shift+H", function(_ctx)
		return { kylver.action.resize_focused(-step, 0) }
	end)
	kylver.bind_if_unbound("Mod+Shift+L", function(_ctx)
		return { kylver.action.resize_focused(step, 0) }
	end)
	kylver.bind_if_unbound("Mod+Shift+K", function(_ctx)
		return { kylver.action.resize_focused(0, -step) }
	end)
	kylver.bind_if_unbound("Mod+Shift+J", function(_ctx)
		return { kylver.action.resize_focused(0, step) }
	end)

	-- Niri-ergonomic scrollable column controls (`kylver.scroll`)
	bind_scroll_cmd("Mod+Home", "focus_column_first")
	bind_scroll_cmd("Mod+End", "focus_column_last")
	bind_scroll_cmd("Mod+BracketLeft", "consume_or_expel_left")
	bind_scroll_cmd("Mod+BracketRight", "consume_or_expel_right")
	bind_scroll_cmd("Mod+R", "switch_preset_column_width")
	bind_scroll_cmd("Mod+Minus", "set_column_width", { spec = "-10%" })
	bind_scroll_cmd("Mod+Equal", "set_column_width", { spec = "+10%" })
	bind_scroll_cmd("Mod+Shift+Minus", "set_window_height", { spec = "-10%" })
	bind_scroll_cmd("Mod+Shift+Equal", "set_window_height", { spec = "+10%" })
	bind_scroll_cmd("Mod+Ctrl+F", "expand_column_to_available_width")
	bind_scroll_cmd("Mod+C", "center_column")
	bind_scroll_cmd("Mod+Ctrl+C", "center_visible_columns")
	bind_scroll_cmd("Mod+T", "toggle_column_tabbed_display")

	-- Focus, master promotion, fullscreen, floating, and session exit
	kylver.bind(kylver.chord("window_focus_next", "Mod+Tab"), function(_ctx)
		return { kylver.action.focus_next() }
	end)
	kylver.bind(kylver.chord("window_focus_prev", "Mod+Shift+Tab"), function(_ctx)
		return { kylver.action.focus_prev() }
	end)
	kylver.bind(kylver.chord("window_swap_master", "Mod+Shift+Return"), function(_ctx)
		return { kylver.action.swap_master() }
	end)
	kylver.bind(kylver.chord("window_toggle_float", "Mod+F"), function(ctx)
		if is_scroll(ctx) then
			return { kylver.action.layout_command("maximize_column") }
		end
		return { kylver.action.toggle_floating() }
	end)
	kylver.bind(kylver.chord("window_toggle_fullscreen", "Mod+Shift+F"), function(_ctx)
		return { kylver.action.toggle_fullscreen() }
	end)
	kylver.bind_if_unbound("Mod+V", function(_ctx)
		return { kylver.action.toggle_floating() }
	end)
	kylver.bind(kylver.chord("window_switch_float_tile", "Mod+Ctrl+V"), function(_ctx)
		return { kylver.action.switch_focus_floating_tiling() }
	end)

	-- Relative workspace navigation (XKB canonical `Prior`/`Next` for PageUp/PageDown, plus aliases)
	local function focus_ws_prev(_ctx: WorkflowContext)
		return { kylver.action.focus_workspace_delta(-1) }
	end
	local function focus_ws_next(_ctx: WorkflowContext)
		return { kylver.action.focus_workspace_delta(1) }
	end
	kylver.bind(kylver.chord("workspace_prev", "Mod+Grave"), function(_ctx)
		return { kylver.action.focus_workspace_previous() }
	end)
	kylver.bind(kylver.chord("workspace_up", "Mod+Prior"), focus_ws_prev)
	kylver.bind_if_unbound("Mod+Page_Up", focus_ws_prev)
	kylver.bind_if_unbound("Mod+U", focus_ws_prev)
	kylver.bind(kylver.chord("workspace_down", "Mod+Next"), focus_ws_next)
	kylver.bind_if_unbound("Mod+Page_Down", focus_ws_next)
	kylver.bind_if_unbound("Mod+I", focus_ws_next)

	-- Move entire column between workspaces on `kylver.scroll`
	bind_scroll_cmd("Mod+Ctrl+Prior", "move_column_to_workspace", { target = "up" })
	bind_scroll_cmd("Mod+Ctrl+Page_Up", "move_column_to_workspace", { target = "up" })
	bind_scroll_cmd("Mod+Ctrl+Next", "move_column_to_workspace", { target = "down" })
	bind_scroll_cmd("Mod+Ctrl+Page_Down", "move_column_to_workspace", { target = "down" })

	for ws = 1, 9 do
		kylver.bind_if_unbound("Mod+" .. tostring(ws), function(_ctx)
			return { kylver.action.switch_workspace(ws) }
		end)
		kylver.bind_if_unbound("Mod+Shift+" .. tostring(ws), function(_ctx)
			return { kylver.action.move_to_workspace(ws) }
		end)
	end
	kylver.bind_if_unbound("Mod+0", function(_ctx)
		return { kylver.action.switch_workspace(10) }
	end)
	kylver.bind_if_unbound("Mod+Shift+0", function(_ctx)
		return { kylver.action.move_to_workspace(10) }
	end)

	-- Hardware audio, MPRIS2 media transport, and display/keyboard backlight keys
	kylver.bind(kylver.chord("audio_volume_up", "XF86AudioRaiseVolume"), function(_ctx)
		return { kylver.action.audio_volume_step(5) }
	end)
	kylver.bind(kylver.chord("audio_volume_down", "XF86AudioLowerVolume"), function(_ctx)
		return { kylver.action.audio_volume_step(-5) }
	end)
	kylver.bind(kylver.chord("audio_mute_toggle", "XF86AudioMute"), function(_ctx)
		return { kylver.action.audio_toggle_mute() }
	end)
	kylver.bind(kylver.chord("audio_mic_mute_toggle", "XF86AudioMicMute"), function(_ctx)
		return { kylver.action.audio_toggle_mic_mute() }
	end)
	kylver.bind(kylver.chord("media_play_pause", "XF86AudioPlay"), function(_ctx)
		return { kylver.action.media_play_pause() }
	end)
	kylver.bind(kylver.chord("media_pause", "XF86AudioPause"), function(_ctx)
		return { kylver.action.media_pause() }
	end)
	kylver.bind(kylver.chord("media_next", "XF86AudioNext"), function(_ctx)
		return { kylver.action.media_next() }
	end)
	kylver.bind(kylver.chord("media_prev", "XF86AudioPrev"), function(_ctx)
		return { kylver.action.media_prev() }
	end)
	kylver.bind("XF86AudioStop", function(_ctx)
		return { kylver.action.media_stop() }
	end)
	kylver.bind(kylver.chord("brightness_up", "XF86MonBrightnessUp"), function(_ctx)
		return { kylver.action.brightness_step(5) }
	end)
	kylver.bind(kylver.chord("brightness_down", "XF86MonBrightnessDown"), function(_ctx)
		return { kylver.action.brightness_step(-5) }
	end)
	kylver.bind(kylver.chord("kbd_brightness_up", "XF86KbdBrightnessUp"), function(_ctx)
		return { kylver.action.kbd_brightness_step(5) }
	end)
	kylver.bind(kylver.chord("kbd_brightness_down", "XF86KbdBrightnessDown"), function(_ctx)
		return { kylver.action.kbd_brightness_step(-5) }
	end)

	-- System overlays, notifications, power menu, bar toggle, and keybind cheatsheet
	kylver.bind(kylver.chord("clipboard_open", "Mod+Shift+V"), function(_ctx)
		return { kylver.action.open_shell_modal("kylver.clipboard") }
	end)
	kylver.bind(kylver.chord("emoji_picker", "Mod+Period"), function(_ctx)
		return { kylver.action.open_shell_modal("kylver.emoji") }
	end)
	kylver.bind(kylver.chord("theme_picker", "Mod+Shift+T"), function(_ctx)
		return { kylver.action.open_shell_modal("kylver.theme-picker") }
	end)
	kylver.bind(kylver.chord("notifications_dnd_toggle", "Mod+Shift+N"), function(_ctx)
		return { kylver.action.notifications_toggle_dnd() }
	end)
	kylver.bind(kylver.chord("notifications_dismiss", "Mod+Ctrl+N"), function(_ctx)
		return { kylver.action.notifications_dismiss() }
	end)
	kylver.bind(kylver.chord("power_menu", "Mod+Shift+P"), function(_ctx)
		return { kylver.action.open_power_menu() }
	end)
	kylver.bind(kylver.chord("bar_toggle", "Mod+Shift+B"), function(_ctx)
		return { kylver.action.toggle_bar() }
	end)
	kylver.bind(kylver.chord("keybinds_cheatsheet", "Mod+Slash"), function(_ctx)
		return { kylver.action.open_shell_modal("menu.keybindings") }
	end)

	-- Session lock and logout/quit
	kylver.bind(kylver.chord("session_lock", "Mod+Escape"), function(_ctx)
		return { kylver.action.lock_session() }
	end)
	kylver.bind(kylver.chord("session_lock_hw", "XF86ScreenSaver"), function(_ctx)
		return { kylver.action.lock_session() }
	end)
	kylver.bind(kylver.chord("session_quit", "Mod+Shift+E"), function(ctx)
		if ctx.defaults.confirm_session_quit == false then
			return { kylver.action.quit() }
		end
		return { kylver.action.open_shell_modal("menu.confirm", { action = "logout" }) }
	end)
end

return Keybinds
