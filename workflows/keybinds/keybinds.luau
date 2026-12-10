--!strict

-- Default `kylver.keybinds` workflow plugin.
-- Binds compositor key chords to pure declarative actions routed through `kylver-core`'s Elm
-- reducer (`(State, Action) -> (DesiredState, Effects[])`).

type ActionSpec = { [string]: any }

type WorkflowContext = {
	terminal: string,
	focused_id: number?,
	window_count: number,
	master_ratio: number,
	focused_floating: boolean,
	defaults: { [string]: any },
}

type KylverActions = {
	close_focused: () -> ActionSpec,
	focus_next: () -> ActionSpec,
	focus_prev: () -> ActionSpec,
	swap_master: () -> ActionSpec,
	toggle_floating: () -> ActionSpec,
	toggle_launcher: () -> ActionSpec,
	open_wallpaper_picker: () -> ActionSpec,
	next_wallpaper: () -> ActionSpec,
	open_capture_overlay: (mode: string?) -> ActionSpec,
	toggle_recording: () -> ActionSpec,
	quit: () -> ActionSpec,
	resize_focused: (dx: number, dy: number) -> ActionSpec,
	resize_master: (delta: number) -> ActionSpec,
	switch_workspace: (workspace: number) -> ActionSpec,
	move_to_workspace: (workspace: number) -> ActionSpec,
	spawn: (program: string, args: { string }?) -> ActionSpec,
}

type KylverApi = {
	bind: (chord: string, handler: (ctx: WorkflowContext) -> { ActionSpec }?) -> (),
	action: KylverActions,
	defaults: { [string]: any },
}

local Keybinds = {}

function Keybinds.setup(kylver: KylverApi)
	local step = if type(kylver.defaults.resize_step_px) == "number"
		then kylver.defaults.resize_step_px
		else 64

	-- Window lifecycle
	kylver.bind("Mod+W", function(_ctx)
		return { kylver.action.close_focused() }
	end)

	-- Application launcher (Rune Start Menu)
	kylver.bind("Mod+Space", function(_ctx)
		return { kylver.action.toggle_launcher() }
	end)

	-- Wallpaper switcher modal and quick cycle
	kylver.bind("Mod+Shift+W", function(_ctx)
		return { kylver.action.open_wallpaper_picker() }
	end)
	kylver.bind("Mod+Ctrl+Space", function(_ctx)
		return { kylver.action.next_wallpaper() }
	end)

	-- Screen & video capture overlay and quick recording toggle
	kylver.bind("Print", function(_ctx)
		return { kylver.action.open_capture_overlay("screenshot") }
	end)
	kylver.bind("Mod+Shift+S", function(_ctx)
		return { kylver.action.open_capture_overlay("screenshot") }
	end)
	kylver.bind("Mod+Shift+R", function(_ctx)
		return { kylver.action.toggle_recording() }
	end)

	-- Terminal launcher (emits Effect::SpawnProcess)
	kylver.bind("Mod+Return", function(ctx)
		return { kylver.action.spawn(ctx.terminal) }
	end)

	-- Keyboard resize effects (1:1 master split & stack divider resize, or floating resize)
	kylver.bind("Mod+Left", function(_ctx)
		return { kylver.action.resize_focused(-step, 0) }
	end)
	kylver.bind("Mod+Right", function(_ctx)
		return { kylver.action.resize_focused(step, 0) }
	end)
	kylver.bind("Mod+Up", function(_ctx)
		return { kylver.action.resize_focused(0, -step) }
	end)
	kylver.bind("Mod+Down", function(_ctx)
		return { kylver.action.resize_focused(0, step) }
	end)

	-- Vim-style resize aliases (Mod+Shift+H/J/K/L)
	kylver.bind("Mod+Shift+H", function(_ctx)
		return { kylver.action.resize_focused(-step, 0) }
	end)
	kylver.bind("Mod+Shift+L", function(_ctx)
		return { kylver.action.resize_focused(step, 0) }
	end)
	kylver.bind("Mod+Shift+K", function(_ctx)
		return { kylver.action.resize_focused(0, -step) }
	end)
	kylver.bind("Mod+Shift+J", function(_ctx)
		return { kylver.action.resize_focused(0, step) }
	end)

	-- Focus, master promotion, floating, and session exit
	kylver.bind("Mod+Tab", function(_ctx)
		return { kylver.action.focus_next() }
	end)
	kylver.bind("Mod+Shift+Tab", function(_ctx)
		return { kylver.action.focus_prev() }
	end)
	kylver.bind("Mod+Shift+Return", function(_ctx)
		return { kylver.action.swap_master() }
	end)
	kylver.bind("Mod+F", function(_ctx)
		return { kylver.action.toggle_floating() }
	end)
	for ws = 1, 5 do
		kylver.bind("Mod+" .. tostring(ws), function(_ctx)
			return { kylver.action.switch_workspace(ws) }
		end)
		kylver.bind("Mod+Shift+" .. tostring(ws), function(_ctx)
			return { kylver.action.move_to_workspace(ws) }
		end)
	end
	kylver.bind("Mod+Shift+E", function(_ctx)
		return { kylver.action.quit() }
	end)
end

return Keybinds
