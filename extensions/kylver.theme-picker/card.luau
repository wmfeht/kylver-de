--!strict
-- kylver.theme-picker/card.luau
-- Theme carousel card: 76% cover-fit preview wallpaper (or procedural mini-desktop
-- palette poster fallback) + subtle bottom vignette + active checkmark pill +
-- Light/Custom tag badges + 24% frosted footer with theme name and 7-swatch strip.

export type ThemePalette = {
	background: string?,
	dark_background: string?,
	darker_background: string?,
	lighter_background: string?,
	foreground: string?,
	accent: string?,
	selection: string?,
	muted: string?,
	red: string?,
	orange: string?,
	yellow: string?,
	green: string?,
	cyan: string?,
	blue: string?,
	magenta: string?,
	[string]: string?,
}

export type ThemeEntry = {
	slug: string,
	name: string,
	dir: string,
	is_user: boolean,
	is_stock: boolean,
	deletable: boolean,
	is_active: boolean,
	is_light: boolean,
	preview_path: string?,
	preview_file_size: number?,
	thumbnail_path: string?,
	background_count: number,
	palette: ThemePalette,
}

export type ThemePickerState = {
	themes: { ThemeEntry },
	filtered: { ThemeEntry },
	selected: number,
	filter: string,
	preview_active: boolean,
	preview_slug: string?,
	deletable_slugs: { [string]: boolean },
	confirm_delete: ThemeEntry?,
	confirm_choice: string,
	drag_start_index: number?,
	last_hero_w: number,
	diffuse_backdrop: boolean,
	live_preview_on_navigate: boolean,
	allow_direct_fallback: { [string]: boolean },
	fallback_timer_id: string?,
	fallback_timer_gen: number,
	opened: boolean,
}

export type CardTransform = {
	x: number,
	y: number,
	translate_x: number,
	translate_y: number,
	scale: number,
	opacity: number,
	z_index: number,
	abs_delta: number,
	is_active: boolean,
}

local Card = {}

Card.LARGE_IMAGE_BYTES = 1048576

local DEFAULT_BG = "#1a1b26"
local DEFAULT_DARK_BG = "#161722"
local DEFAULT_DARKER_BG = "#12131c"
local DEFAULT_LIGHTER_BG = "#24283b"
local DEFAULT_FG = "#c0caf5"
local DEFAULT_MUTED = "#565f89"
local DEFAULT_ACCENT = "#7aa2f7"
local DEFAULT_RED = "#f7768e"
local DEFAULT_YELLOW = "#e0af68"
local DEFAULT_GREEN = "#9ece6a"
local DEFAULT_BLUE = "#7aa2f7"
local DEFAULT_CYAN = "#7dcfff"

local SWATCH_ORDER: { { key: string, fallback: string } } = {
	{ key = "accent", fallback = "#7aa2f7" },
	{ key = "red", fallback = "#f7768e" },
	{ key = "orange", fallback = "#ff9e64" },
	{ key = "yellow", fallback = "#e0af68" },
	{ key = "green", fallback = "#9ece6a" },
	{ key = "blue", fallback = "#7aa2f7" },
	{ key = "magenta", fallback = "#bb9af7" },
}

local function resolve_radius(corner_radius: number, max_radius: number): number
	if corner_radius <= 0 then
		return 0
	end
	return math.min(corner_radius, max_radius)
end

local function palette_color(palette: ThemePalette?, key: string, fallback: string): string
	local pal_any: any = palette
	if type(pal_any) == "table" then
		local value = pal_any[key]
		if type(value) == "string" and value ~= "" then
			return value
		end
	end
	return fallback
end

--- Strictly validates that an image source is a safe local absolute filesystem path
--- starting with `/`, with zero `..` segments, zero control bytes, zero backslashes,
--- zero UNC `//` prefixes, and zero remote URL schemes (`://`).
function Card.sanitize_local_image_path(raw: any): string?
	if type(raw) ~= "string" then
		return nil
	end
	local path: string = raw
	local len = #path
	if len < 2 then
		return nil
	end
	-- Must start with a single leading `/` (rejects relative paths, http://, file://, data:, etc.)
	if string.byte(path, 1) ~= 47 then
		return nil
	end
	-- Reject UNC-like `//...` prefix and embedded URI schemes
	if string.byte(path, 2) == 47 or string.find(path, "://", 1, true) ~= nil then
		return nil
	end
	-- Reject control bytes (0x00..0x1F, 0x7F) and backslashes (`\`)
	for i = 1, len do
		local b = string.byte(path, i)
		if b == nil or b < 0x20 or b == 0x7F or b == 92 then
			return nil
		end
	end
	-- Reject any `..` traversal segment
	for segment in string.gmatch(path, "[^/]+") do
		if segment == ".." then
			return nil
		end
	end
	return path
end

local function first_utf8_char(s: string): string
	local len = #s
	if len == 0 then
		return ""
	end
	local lead = string.byte(s, 1)
	if lead == nil then
		return ""
	end
	if lead < 0x80 then
		return string.upper(string.sub(s, 1, 1))
	end
	local char_end = 1
	while char_end < len do
		local next_byte = string.byte(s, char_end + 1)
		if next_byte ~= nil and next_byte >= 0x80 and next_byte <= 0xBF then
			char_end += 1
		else
			break
		end
	end
	return string.sub(s, 1, char_end)
end

local function theme_monogram(name: string): string
	local letters: { string } = {}
	for word in string.gmatch(name, "%S+") do
		local first = first_utf8_char(word)
		if first ~= "" then
			table.insert(letters, first)
			if #letters >= 2 then
				break
			end
		end
	end
	if #letters == 0 then
		return "T"
	end
	return table.concat(letters, "")
end

--- Procedural mini-desktop palette poster rendered when a theme has no valid preview
--- wallpaper: diagonal background -> lighter_background gradient, stylized mini-bar
--- and mini-window chrome mockup + monogram badge in accent + 7 ANSI color bars.
local function render_palette_poster(
	entry: ThemeEntry,
	width: number,
	height: number,
	corner_radius: number
): ViewNode
	local pal = entry.palette
	local bg = palette_color(pal, "background", DEFAULT_BG)
	local dark_bg = palette_color(pal, "dark_background", DEFAULT_DARK_BG)
	local darker_bg = palette_color(pal, "darker_background", DEFAULT_DARKER_BG)
	local lighter = palette_color(pal, "lighter_background", DEFAULT_LIGHTER_BG)
	local accent = palette_color(pal, "accent", DEFAULT_ACCENT)
	local fg = palette_color(pal, "foreground", DEFAULT_FG)
	local muted = palette_color(pal, "muted", DEFAULT_MUTED)
	local red = palette_color(pal, "red", DEFAULT_RED)
	local yellow = palette_color(pal, "yellow", DEFAULT_YELLOW)
	local green = palette_color(pal, "green", DEFAULT_GREEN)
	local blue = palette_color(pal, "blue", DEFAULT_BLUE)
	local cyan = palette_color(pal, "cyan", DEFAULT_CYAN)

	local mono_radius = resolve_radius(corner_radius, 12)
	local window_radius = resolve_radius(corner_radius, 10)
	local chrome_bar_radius = resolve_radius(corner_radius, 5)
	local bar_radius = resolve_radius(corner_radius, 4)
	local dot_radius = if corner_radius <= 0 then 0 else 999

	local inner_w = math.max(180, width - 36)
	local window_w = math.max(160, math.floor(width * 0.66))

	local ansi_bars: { ViewNode } = {}
	for i, spec in ipairs(SWATCH_ORDER) do
		local swatch = palette_color(pal, spec.key, spec.fallback)
		table.insert(
			ansi_bars,
			ui.box({
				key = string.format("theme-poster-bar:%s:%d", entry.slug, i),
				width = 28,
				height = 9,
				radius = bar_radius,
				bg = swatch,
			})
		)
	end

	-- Stylized top mini-bar chrome
	local mini_bar = ui.row({
		key = "theme-poster-bar-chrome:" .. entry.slug,
		width = inner_w,
		height = 14,
		radius = chrome_bar_radius,
		bg = darker_bg,
		padding = { h = 8 },
		align = "center",
		justify = "space-between",
	}, {
		ui.row({
			gap = 4,
			align = "center",
		}, {
			ui.box({ width = 16, height = 5, radius = dot_radius, bg = accent }),
			ui.box({ width = 8, height = 5, radius = dot_radius, bg = muted, opacity = 0.5 }),
			ui.box({ width = 8, height = 5, radius = dot_radius, bg = muted, opacity = 0.35 }),
		}),
		ui.row({
			gap = 4,
			align = "center",
		}, {
			ui.box({ width = 5, height = 5, radius = dot_radius, bg = green }),
			ui.box({ width = 18, height = 5, radius = dot_radius, bg = fg, opacity = 0.45 }),
		}),
	})

	-- Stylized floating mini-window chrome with accent monogram badge
	local mini_window = ui.col({
		key = "theme-poster-window:" .. entry.slug,
		width = window_w,
		radius = window_radius,
		bg = dark_bg,
		border_color = lighter,
		border_width = 1,
		padding = { v = 10, h = 14 },
		gap = 10,
		align = "center",
	}, {
		ui.row({
			width = window_w - 28,
			align = "center",
			justify = "space-between",
		}, {
			ui.row({
				gap = 4,
				align = "center",
			}, {
				ui.box({ width = 6, height = 6, radius = dot_radius, bg = red }),
				ui.box({ width = 6, height = 6, radius = dot_radius, bg = yellow }),
				ui.box({ width = 6, height = 6, radius = dot_radius, bg = green }),
			}),
			ui.box({
				width = 48,
				height = 4,
				radius = dot_radius,
				bg = muted,
				opacity = 0.45,
			}),
		}),
		ui.row({
			gap = 12,
			align = "center",
			justify = "center",
		}, {
			ui.box({
				key = "theme-poster-monogram:" .. entry.slug,
				width = 52,
				height = 52,
				radius = mono_radius,
				bg = accent,
				align = "center",
				justify = "center",
			}, {
				ui.text(theme_monogram(entry.name), {
					font_size = 20,
					font_weight = "bold",
					color = bg,
					align = "center",
				}),
			}),
			ui.col({
				gap = 5,
				justify = "center",
			}, {
				ui.text(entry.name, {
					font_size = 13,
					font_weight = "semibold",
					color = fg,
					opacity = 0.92,
					ellipsize = true,
				}),
				ui.row({ gap = 5, align = "center" }, {
					ui.box({ width = 34, height = 5, radius = dot_radius, bg = blue, opacity = 0.85 }),
					ui.box({ width = 50, height = 5, radius = dot_radius, bg = cyan, opacity = 0.7 }),
				}),
				ui.row({ gap = 5, align = "center" }, {
					ui.box({ width = 62, height = 5, radius = dot_radius, bg = muted, opacity = 0.55 }),
					ui.box({ width = 24, height = 5, radius = dot_radius, bg = accent, opacity = 0.75 }),
				}),
			}),
		}),
	})

	return ui.col({
		key = "theme-poster:" .. entry.slug,
		width = width,
		height = height,
		padding = { top = 12, right = 18, bottom = 14, left = 18 },
		align = "center",
		justify = "space-between",
		gradient = {
			angle_deg = 135,
			stops = {
				{ pos = 0.0, color = bg },
				{ pos = 1.0, color = lighter },
			},
		},
	}, {
		mini_bar,
		mini_window,
		ui.row({
			key = "theme-poster-bars:" .. entry.slug,
			gap = 8,
			align = "center",
			justify = "center",
		}, ansi_bars),
	})
end

function Card.render(
	entry: ThemeEntry,
	index: number,
	hero_w: number,
	hero_h: number,
	transform: CardTransform,
	modal_ctx: any,
	allow_fallback: boolean?
): ViewNode
	local corner_radius: number = if type(modal_ctx) == "table" and type(modal_ctx.corner_radius) == "number"
		then modal_ctx.corner_radius
		else 12
	local reduce_motion: boolean = type(modal_ctx) == "table" and modal_ctx.reduce_motion == true
	local is_light: boolean = type(modal_ctx) == "table" and modal_ctx.is_light == true
	local card_radius = resolve_radius(corner_radius, 14)
	local swatch_radius = resolve_radius(corner_radius, 4)
	local badge_radius = if corner_radius <= 0 then 0 else 999

	local media_h = math.floor(hero_h * 0.76)
	local footer_h = hero_h - media_h
	local vignette_h = math.floor(media_h * 0.42)

	local decode_w = if transform.is_active then hero_w else math.floor(hero_w * 0.55)
	local decode_h = if transform.is_active then media_h else math.floor(media_h * 0.55)

	local safe_thumb = Card.sanitize_local_image_path(entry.thumbnail_path)
	local safe_preview = Card.sanitize_local_image_path(entry.preview_path)
	local img_source: string? = nil
	if safe_thumb ~= nil then
		img_source = safe_thumb
	elseif safe_preview ~= nil then
		if
			allow_fallback == true
			or entry.preview_file_size == nil
			or entry.preview_file_size <= Card.LARGE_IMAGE_BYTES
		then
			img_source = safe_preview
		end
	end

	local media_children: { ViewNode } = {}
	if img_source ~= nil then
		table.insert(
			media_children,
			ui.image({
				key = "theme-img:" .. entry.slug,
				source = img_source,
				width = hero_w,
				height = media_h,
				fit = "cover",
				decode_width = decode_w,
				decode_height = decode_h,
				placeholder_bg = palette_color(entry.palette, "background", "surface.raised"),
			})
		)
	else
		table.insert(media_children, render_palette_poster(entry, hero_w, media_h, corner_radius))
	end

	-- Subtle bottom gradient vignette so the transition into the frosted footer stays crisp
	table.insert(
		media_children,
		ui.box({
			key = "theme-vignette:" .. entry.slug,
			x = 0,
			y = media_h - vignette_h,
			width = hero_w,
			height = vignette_h,
			gradient = {
				angle_deg = 180,
				stops = {
					{ pos = 0.0, color = "#00000000" },
					{ pos = 1.0, color = "#00000066" },
				},
			},
		})
	)

	-- Subtle Light / Custom tag badges in top-left corner
	local tag_badges: { ViewNode } = {}
	if entry.is_light == true then
		table.insert(
			tag_badges,
			ui.box({
				key = "theme-tag-light:" .. entry.slug,
				padding = { v = 3, h = 8 },
				radius = badge_radius,
				bg = "surface.overlay",
				backdrop_blur = 8,
				align = "center",
				justify = "center",
			}, {
				ui.text("Light", {
					font_size = 10,
					font_weight = "semibold",
					color = "text.strong",
				}),
			})
		)
	end
	if entry.is_user == true then
		table.insert(
			tag_badges,
			ui.box({
				key = "theme-tag-custom:" .. entry.slug,
				padding = { v = 3, h = 8 },
				radius = badge_radius,
				bg = "surface.overlay",
				backdrop_blur = 8,
				align = "center",
				justify = "center",
			}, {
				ui.text("Custom", {
					font_size = 10,
					font_weight = "semibold",
					color = "accent.fg",
				}),
			})
		)
	end
	if #tag_badges > 0 then
		table.insert(
			media_children,
			ui.row({
				key = "theme-tags:" .. entry.slug,
				x = 12,
				y = 12,
				gap = 6,
				align = "center",
			}, tag_badges)
		)
	end

	-- Active theme checkmark pill in top-right corner
	if entry.is_active == true then
		table.insert(
			media_children,
			ui.box({
				key = "theme-active-badge:" .. entry.slug,
				x = hero_w - 38,
				y = 12,
				width = 26,
				height = 26,
				radius = badge_radius,
				bg = "surface.accent",
				align = "center",
				justify = "center",
			}, {
				ui.text("✓", {
					font_size = 13,
					font_weight = "bold",
					color = "text.inverse",
					align = "center",
				}),
			})
		)
	end

	-- 7-swatch palette strip in the frosted footer
	local swatches: { ViewNode } = {}
	for i, spec in ipairs(SWATCH_ORDER) do
		local hex = palette_color(entry.palette, spec.key, spec.fallback)
		table.insert(
			swatches,
			ui.box({
				key = string.format("theme-swatch:%s:%d", entry.slug, i),
				width = 22,
				height = 8,
				radius = swatch_radius,
				bg = hex,
			})
		)
	end

	local scrim_opacity = 0.0
	if transform.abs_delta == 1 then
		scrim_opacity = if is_light then 0.22 else 0.28
	elseif transform.abs_delta == 2 then
		scrim_opacity = if is_light then 0.38 else 0.48
	elseif transform.abs_delta >= 3 then
		scrim_opacity = if is_light then 0.50 else 0.62
	end

	local card_motion: SpringSpec = if reduce_motion then "none" else { duration = 0.34, bounce = 0.10 }
	local card_transition: TransitionSpec? = if reduce_motion
		then nil
		else {
			opacity = 0.0,
			scale = 0.90,
			enter_spring = "glide",
			exit_spring = "snap",
		}
	local card_shadow: BoxShadowSpec? = if transform.is_active
		then nil
		else {
			x = 0,
			y = 12,
			blur = 28,
			spread = 0,
			color = "#00000055",
		}

	local card_body = ui.col({
		key = "theme-card-body:" .. entry.slug,
		width = hero_w,
		height = hero_h,
	}, {
		ui.stack({
			key = "theme-media:" .. entry.slug,
			width = hero_w,
			height = media_h,
			clip = true,
		}, media_children),
		ui.col({
			key = "theme-footer:" .. entry.slug,
			width = hero_w,
			height = footer_h,
			padding = { v = 10, h = 18 },
			gap = 8,
			justify = "center",
			bg = "surface.base",
			backdrop_blur = 12,
		}, {
			ui.text(entry.name, {
				key = "theme-name:" .. entry.slug,
				font_size = 15,
				font_weight = "semibold",
				color = "text.strong",
				ellipsize = true,
			}),
			ui.row({
				key = "theme-swatches:" .. entry.slug,
				gap = 6,
				align = "center",
			}, swatches),
		}),
	})

	local card_scrim = ui.box({
		key = "theme-card-scrim:" .. entry.slug,
		x = 0,
		y = 0,
		width = hero_w,
		height = hero_h,
		radius = card_radius,
		bg = "#000000",
		opacity = scrim_opacity,
		motion = card_motion,
	})

	local surface_role: SurfaceEffectsRole = if transform.is_active then "card" else "none"

	return ui.stack({
		key = "theme-card:" .. entry.slug,
		x = transform.x,
		y = transform.y,
		width = hero_w,
		height = hero_h,
		radius = card_radius,
		bg = palette_color(entry.palette, "background", DEFAULT_BG),
		clip = true,
		translate_x = transform.translate_x,
		translate_y = transform.translate_y,
		scale = transform.scale,
		opacity = transform.opacity,
		z_index = transform.z_index,
		press_scale = 0.985,
		motion = card_motion,
		transition = card_transition,
		shadow = card_shadow,
		surface_effects = surface_role,
		on_press = ui.action("select_card", { index = index, slug = entry.slug }),
	}, { card_body, card_scrim })
end

return Card
