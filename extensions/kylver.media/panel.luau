--!strict
-- SPDX-License-Identifier: MIT

export type MediaPlayer = {
	key: string,
	bus_name: string?,
	identity: string?,
	playback_status: string?,
	title: string?,
	artist: string?,
	album: string?,
	art_url: string?,
	track_id: string?,
	length_us: number?,
	position_us: number?,
	position_updated_at_ms: number?,
	can_play: boolean?,
	can_pause: boolean?,
	can_go_next: boolean?,
	can_go_previous: boolean?,
	can_seek: boolean?,
	can_control: boolean?,
	is_proxy: boolean?,
	has_active_audio_stream: boolean?,
}

export type PanelRenderOpts = {
	scrub_seconds: number?,
	now_ms: number?,
}

local Panel = {}

local function is_finite_number(value: any): boolean
	return type(value) == "number" and value == value and value ~= math.huge and value ~= -math.huge
end

function Panel.trim(value: string?): string
	if type(value) ~= "string" then
		return ""
	end
	return (string.gsub(value, "^%s*(.-)%s*$", "%1"))
end

function Panel.has_metadata(player: MediaPlayer?): boolean
	if player == nil then
		return false
	end
	return Panel.trim(player.title) ~= "" or Panel.trim(player.artist) ~= ""
end

function Panel.is_playing(player: MediaPlayer?): boolean
	if player == nil then
		return false
	end
	return string.lower(tostring(player.playback_status or "")) == "playing"
end

function Panel.has_valid_length(player: MediaPlayer?): boolean
	if player == nil then
		return false
	end
	local len = player.length_us
	return len ~= nil and is_finite_number(len) and len > 0
end

function Panel.format_duration(seconds: number): string
	if not is_finite_number(seconds) or seconds < 0 then
		return "00:00"
	end
	local total = math.floor(seconds)
	if total >= 3600 then
		local hours = math.floor(total / 3600)
		local mins = math.floor((total % 3600) / 60)
		local secs = total % 60
		return string.format("%d:%02d:%02d", hours, mins, secs)
	end
	local mins = math.floor(total / 60)
	local secs = total % 60
	return string.format("%02d:%02d", mins, secs)
end

function Panel.estimate_position_us(player: MediaPlayer, now_ms: number?): number
	local raw_len = player.length_us
	local len_us: number? = if raw_len ~= nil and is_finite_number(raw_len) and raw_len > 0 then raw_len else nil
	local raw_pos = player.position_us
	local base_us = if raw_pos ~= nil and is_finite_number(raw_pos) and raw_pos >= 0 then raw_pos else 0

	local estimated = base_us
	local updated_ms = player.position_updated_at_ms
	if Panel.is_playing(player) and updated_ms ~= nil and is_finite_number(updated_ms) then
		local current_ms = if now_ms ~= nil and is_finite_number(now_ms) then now_ms else os.time() * 1000
		local elapsed_ms = current_ms - updated_ms
		if elapsed_ms > 0 then
			estimated = base_us + elapsed_ms * 1000
		end
	end

	if estimated < 0 then
		estimated = 0
	end
	if len_us ~= nil and estimated > len_us then
		estimated = len_us
	end
	return math.floor(estimated)
end

local function decode_percent_uri(path: string): string
	return (string.gsub(path, "%%(%x%x)", function(hex: string): string
		local byte = tonumber(hex, 16)
		if byte == nil then
			return "%" .. hex
		end
		return string.char(byte)
	end))
end

local function is_safe_local_art_path(path: string): boolean
	if #path <= 1 or string.sub(path, 1, 1) ~= "/" then
		return false
	end
	for i = 1, #path do
		local b = string.byte(path, i)
		if b <= 31 or b == 92 then
			return false
		end
	end
	local pos = 1
	local len = #path
	while pos <= len do
		local slash = string.find(path, "/", pos, true)
		local seg_end = if slash ~= nil then slash - 1 else len
		if string.sub(path, pos, seg_end) == ".." then
			return false
		end
		if slash == nil then
			break
		end
		pos = slash + 1
	end
	return true
end

function Panel.sanitize_art_source(art_url: string?): string?
	local cleaned = Panel.trim(art_url)
	if cleaned == "" then
		return nil
	end
	local lower = string.lower(cleaned)
	local candidate: string
	if string.sub(lower, 1, 17) == "file://localhost/" then
		local raw_path = string.match(string.sub(cleaned, 17), "^([^?#]*)") or ""
		candidate = decode_percent_uri(raw_path)
	elseif string.sub(lower, 1, 8) == "file:///" then
		local raw_path = string.match(string.sub(cleaned, 8), "^([^?#]*)") or ""
		candidate = decode_percent_uri(raw_path)
	elseif string.sub(cleaned, 1, 1) == "/" then
		candidate = cleaned
	else
		return nil
	end
	if not is_safe_local_art_path(candidate) then
		return nil
	end
	return candidate
end

local function status_label(status: string?): string?
	local lower = string.lower(tostring(status or ""))
	if lower == "playing" then
		return "Playing"
	elseif lower == "paused" then
		return "Paused"
	end
	return nil
end

local function source_icon(player: MediaPlayer): string
	local id = string.lower(table.concat({
		player.key or "",
		player.identity or "",
		player.bus_name or "",
	}, " "))
	for _, needle in ipairs({ "firefox", "chromium", "chrome", "brave", "vivaldi", "zen", "librewolf", "edge" }) do
		if string.find(id, needle, 1, true) ~= nil then
			return "globe"
		end
	end
	return "music"
end

local function render_album_art(art_url: string?): ViewNode
	local source = Panel.sanitize_art_source(art_url)
	if source ~= nil then
		return ui.image({
			key = "media-album-art",
			source = source,
			width = 64,
			height = 64,
			fit = "cover",
			decode_width = 128,
			decode_height = 128,
			radius = 6,
			placeholder_bg = "surface.raised",
		})
	end

	return ui.box({
		key = "media-album-art-fallback",
		width = 64,
		height = 64,
		align = "center",
		justify = "center",
		bg = "surface.raised",
		radius = 6,
	}, {
		ui.icon({
			key = "media-album-art-fallback-icon",
			glyph = "󰝚",
			size = 28,
			color = "text.accent",
		}),
	})
end

local function render_seek_section(
	active: MediaPlayer,
	inner_w: number,
	font_scale: number,
	opts: PanelRenderOpts?
): ViewNode?
	local length_us = active.length_us
	if length_us == nil or not is_finite_number(length_us) or length_us <= 0 then
		return nil
	end
	local length_s = math.max(1, math.floor(length_us / 1000000))
	local can_seek = (active.can_seek == true) and (active.can_control ~= false)

	local elapsed_s: number
	local scrub_s = if opts ~= nil then opts.scrub_seconds else nil
	if scrub_s ~= nil and is_finite_number(scrub_s) then
		elapsed_s = math.clamp(math.floor(scrub_s + 0.5), 0, length_s)
	else
		local now_ms = if opts ~= nil then opts.now_ms else nil
		local pos_us = Panel.estimate_position_us(active, now_ms)
		elapsed_s = math.clamp(math.floor(pos_us / 1000000), 0, length_s)
	end

	local time_gap = 8
	local time_w = math.ceil((if length_s >= 3600 then 52 else 40) * font_scale)
	local inline_slider_w = inner_w - 2 * time_w - 2 * time_gap
	local elapsed_node = ui.text(Panel.format_duration(elapsed_s), {
		key = "media-seek-elapsed",
		width = if inline_slider_w >= 80 then time_w else nil,
		align = "left",
		font_family = "mono",
		font_size = 11,
		color = "text.base",
	})
	local total_node = ui.text(Panel.format_duration(length_s), {
		key = "media-seek-total",
		width = if inline_slider_w >= 80 then time_w else nil,
		align = "right",
		font_family = "mono",
		font_size = 11,
		color = "text.base",
	})

	if inline_slider_w >= 80 then
		return ui.row({
			key = "media-seek-section",
			width = inner_w,
			align = "center",
			gap = time_gap,
		}, {
			elapsed_node,
			ui.slider({
				key = "media-seek-slider",
				tooltip = "Seek",
				width = inline_slider_w,
				min = 0,
				max = length_s,
				step = 1,
				value = elapsed_s,
				disabled = not can_seek,
				on_change = "seek_preview",
				on_commit = "seek_commit",
			}),
			total_node,
		})
	end

	return ui.col({
		key = "media-seek-section",
		width = inner_w,
		gap = 4,
	}, {
		ui.slider({
			key = "media-seek-slider",
			tooltip = "Seek",
			width = inner_w,
			min = 0,
			max = length_s,
			step = 1,
			value = elapsed_s,
			disabled = not can_seek,
			on_change = "seek_preview",
			on_commit = "seek_commit",
		}),
		ui.row({
			key = "media-seek-timestamps",
			width = inner_w,
			align = "center",
			justify = "space-between",
		}, {
			elapsed_node,
			total_node,
		}),
	})
end

function Panel.render(
	active: MediaPlayer?,
	players: { MediaPlayer },
	panel_ctx: PanelCtx?,
	opts: PanelRenderOpts?
): ViewNode?
	if active == nil then
		return nil
	end

	local title = Panel.trim(active.title)
	local artist = Panel.trim(active.artist)
	local album = Panel.trim(active.album)
	if title == "" and artist == "" then
		return nil
	end

	local raw_ctx: any = panel_ctx
	local inner_w = if type(raw_ctx) == "table" and is_finite_number(raw_ctx.width) and raw_ctx.width > 0
		then math.floor(raw_ctx.width)
		else 290
	local font_scale = if type(raw_ctx) == "table"
			and is_finite_number(raw_ctx.font_scale)
			and raw_ctx.font_scale > 0
		then raw_ctx.font_scale
		else 1.0

	local playing = Panel.is_playing(active)
	local toggle_label = if playing then "Pause" else "Play"
	local can_control = active.can_control ~= false
	local can_prev = can_control and (active.can_go_previous ~= false)
	local can_next = can_control and (active.can_go_next ~= false)
	local can_toggle = can_control
		and (if playing then (active.can_pause ~= false) else (active.can_play ~= false))

	local meta_children: { ViewNode } = {}
	if title ~= "" then
		table.insert(
			meta_children,
			ui.text(title, {
				key = "media-panel-title",
				font_size = 15,
				font_weight = "bold",
				color = "text.strong",
				ellipsize = true,
			})
		)
	end
	if artist ~= "" then
		table.insert(
			meta_children,
			ui.text(artist, {
				key = "media-panel-artist",
				font_size = 13,
				color = "text.base",
				ellipsize = true,
			})
		)
	end
	if album ~= "" then
		table.insert(
			meta_children,
			ui.text(album, {
				key = "media-panel-album",
				font_size = 12,
				color = "text.base",
				ellipsize = true,
			})
		)
	end

	local children: { ViewNode } = {
		ui.row({
			key = "media-panel-hero",
			width = inner_w,
			align = "center",
			gap = 12,
		}, {
			render_album_art(active.art_url),
			ui.col({
				key = "media-panel-meta",
				flex = 1,
				min_width = 0,
				gap = 3,
				justify = "center",
			}, meta_children),
		}),
	}

	local seek_node = render_seek_section(active, inner_w, font_scale, opts)
	if seek_node ~= nil then
		table.insert(children, seek_node)
	end

	table.insert(
		children,
		ui.row({
			key = "media-transport",
			width = inner_w,
			align = "center",
			justify = "center",
			gap = 12,
		}, {
			ui.button({
				key = "media-btn-previous",
				a11y_label = "Previous",
				label = "",
				icon = "󰒮",
				width = 36,
				height = 36,
				padding = 0,
				font_size = 20,
				variant = "ghost",
				disabled = not can_prev,
				tooltip = "Previous",
				on_press = if can_prev then ui.action("previous") else nil,
			}),
			ui.button({
				key = "media-btn-play-pause",
				a11y_label = toggle_label,
				label = "",
				icon = if playing then "󰏤" else "󰐊",
				width = 48,
				height = 36,
				font_size = 22,
				variant = "primary",
				bg = if can_toggle then "accent" else nil,
				color = if can_toggle then "text.inverse" else nil,
				active = playing,
				disabled = not can_toggle,
				tooltip = toggle_label,
				on_press = if can_toggle then ui.action("play_pause") else nil,
			}),
			ui.button({
				key = "media-btn-next",
				a11y_label = "Next",
				label = "",
				icon = "󰒭",
				width = 36,
				height = 36,
				padding = 0,
				font_size = 20,
				variant = "ghost",
				disabled = not can_next,
				tooltip = "Next",
				on_press = if can_next then ui.action("next") else nil,
			}),
		})
	)

	if #players > 1 then
		table.insert(children, ui.separator({ key = "media-sources-sep" }))

		local source_rows: { ViewNode } = {}
		for _, player in ipairs(players) do
			local ident = Panel.trim(player.identity)
			local label = if ident ~= "" then ident else player.key
			local p_title = Panel.trim(player.title)
			local p_artist = Panel.trim(player.artist)
			local subtitle: string? = if p_title ~= ""
				then p_title
				elseif p_artist ~= "" then p_artist
				else nil
			local is_active = player.key == active.key

			table.insert(
				source_rows,
				ui.menu_row({
					key = "media-source:" .. player.key,
					label = label,
					subtitle = subtitle,
					trailing_text = status_label(player.playback_status),
					icon = source_icon(player),
					checked = is_active,
					on_press = ui.action("select_source", { key = player.key }),
				})
			)
		end

		table.insert(
			children,
			ui.col({
				key = "media-sources-section",
				width = inner_w,
				gap = 4,
			}, {
				ui.section_header({
					key = "media-sources-header",
					title = "Sources",
				}),
				ui.col({
					key = "media-sources",
					width = inner_w,
					gap = 2,
				}, source_rows),
			})
		)
	end

	return ui.col({
		key = "media-popup",
		width = inner_w,
		gap = 12,
		on_key = ui.action("panel_key"),
	}, children)
end

return Panel
