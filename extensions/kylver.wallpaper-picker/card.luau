--!strict
-- SPDX-License-Identifier: MIT

-- kylver.wallpaper-picker/card.luau
-- Full-bleed 16:9 cover-fit wallpaper card with minimal active (✓) badge.

export type WallpaperEntry = {
	path: string,
	filename: string,
	label: string,
	theme_slug: string,
	is_user: boolean,
	is_video: boolean,
	is_hdr: boolean?,
	is_active: boolean,
	thumbnail_path: string?,
	width: number?,
	height: number?,
	file_size: number?,
}

export type WallpaperOutputTarget = {
	name: string,
	wallpaper: string?,
	source: string?,
}

export type WallpaperPickerState = {
	wallpapers: { WallpaperEntry },
	selected: number,
	query_opts: BackgroundsOpts,
	drag_start_index: number?,
	last_hero_w: number,
	diffuse_backdrop: boolean,
	allow_direct_fallback: { [string]: boolean },
	fallback_timer_id: string?,
	opened: boolean,
	mode: string,
	outputs: { WallpaperOutputTarget },
	outputs_available: boolean,
	mirrored_outputs: { [string]: string },
	default_wallpaper: string?,
	span_wallpaper: string?,
	fallback_output: string?,
	target_output: string?,
	wallpaper_dirs: { string },
	user_wallpaper_dirs: { string },
	primary_wallpaper_dir: string?,
	can_choose_image: boolean,
	can_open_folder: boolean,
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

local LARGE_IMAGE_BYTES = 1048576

local function resolve_radius(corner_radius: number, max_radius: number): number
	if corner_radius <= 0 then
		return 0
	end
	return math.min(corner_radius, max_radius)
end

function Card.target_wallpaper(state: WallpaperPickerState): (boolean, string?)
	if state.mode == "span" then
		if state.outputs_available or state.span_wallpaper ~= nil or state.default_wallpaper ~= nil then
			return true, state.span_wallpaper or state.default_wallpaper
		end
		return false, nil
	end
	if state.mode == "per-monitor" then
		local target = state.target_output
		if type(target) == "string" and target ~= "" and target ~= "all" then
			for _, out in ipairs(state.outputs) do
				if out.name == target then
					return true, out.wallpaper
				end
			end
			return true, nil
		end
		if state.outputs_available or state.default_wallpaper ~= nil then
			return true, state.default_wallpaper
		end
		return false, nil
	end
	if state.outputs_available or state.default_wallpaper ~= nil then
		return true, state.default_wallpaper
	end
	return false, nil
end

function Card.is_applied(state: WallpaperPickerState, entry: WallpaperEntry): boolean
	local known, target_path = Card.target_wallpaper(state)
	if known then
		return type(target_path) == "string" and target_path ~= "" and entry.path == target_path
	end
	return entry.is_active == true
end

function Card.description(
	entry: WallpaperEntry,
	index: number,
	count: number,
	selected: boolean,
	applied: boolean
): string
	local name = if entry.label ~= "" then entry.label
		elseif entry.filename ~= "" then entry.filename
		else string.match(entry.path, "[^/]+$") or entry.path
	local selection = if selected then "selected" else "not selected"
	local applied_label = if applied then ", applied" else ""
	local hdr_label = if entry.is_hdr == true then ", HDR" else ""
	return string.format("%s, %d of %d, %s%s%s", name, index, count, selection, applied_label, hdr_label)
end

function Card.render(
	state: WallpaperPickerState,
	index: number,
	hero_w: number,
	hero_h: number,
	transform: CardTransform,
	modal_ctx: any
): any
	local entry = state.wallpapers[index]
	local corner_radius: number = if type(modal_ctx.corner_radius) == "number"
		then modal_ctx.corner_radius
		else 10
	local reduce_motion: boolean = modal_ctx.reduce_motion == true
	local is_light: boolean = modal_ctx.is_light == true
	local card_radius = resolve_radius(corner_radius, 14)
	local badge_radius = if corner_radius <= 0 then 0 else 999

	local decode_w = if transform.is_active then hero_w else math.floor(hero_w * 0.55)
	local decode_h = if transform.is_active then hero_h else math.floor(hero_h * 0.55)

	local img_source: string? = nil
	if type(entry.thumbnail_path) == "string" and entry.thumbnail_path ~= "" then
		img_source = entry.thumbnail_path
	elseif
		entry.is_video ~= true
		and (
			state.allow_direct_fallback[entry.path] == true
			or entry.file_size == nil
			or entry.file_size <= LARGE_IMAGE_BYTES
		)
	then
		img_source = entry.path
	end

	local children: { any } = {}
	if img_source ~= nil then
		table.insert(
			children,
			ui.image({
				key = "wp-img:" .. entry.path,
				source = img_source,
				width = hero_w,
				height = hero_h,
				radius = card_radius,
				fit = "cover",
				decode_width = decode_w,
				decode_height = decode_h,
				placeholder_bg = "surface.raised",
			})
		)
	else
		table.insert(
			children,
			ui.box({
				key = "wp-placeholder:" .. entry.path,
				width = hero_w,
				height = hero_h,
				radius = card_radius,
				bg = "surface.raised",
			})
		)
	end

	if entry.is_hdr == true then
		table.insert(
			children,
			ui.box({
				key = "wp-hdr-badge:" .. entry.path,
				x = 12,
				y = 12,
				padding = { v = 4, h = 8 },
				radius = badge_radius,
				bg = "surface.base",
				border = { width = 1, color = "border.subtle" },
				align = "center",
				justify = "center",
			}, {
				ui.text("HDR", {
					font_size = 10,
					font_weight = "bold",
					color = "text.strong",
					align = "center",
				}),
			})
		)
	end

	local applied = Card.is_applied(state, entry)
	if applied then
		table.insert(
			children,
			ui.box({
				key = "wp-active-badge:" .. entry.path,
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
					color = "surface.base",
					align = "center",
				}),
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

	local card_motion: any = if reduce_motion then "none" else { duration = 0.34, bounce = 0.10 }

	table.insert(
		children,
		ui.box({
			key = "wp-card-scrim:" .. entry.path,
			x = 0,
			y = 0,
			width = hero_w,
			height = hero_h,
			radius = card_radius,
			bg = "#000000",
			opacity = scrim_opacity,
			motion = card_motion,
		})
	)

	local card_props: { [string]: any } = {
		key = "wp-card:" .. entry.path,
		tooltip = (if transform.is_active then "Apply " else "Select ")
			.. Card.description(entry, index, #state.wallpapers, transform.is_active, applied),
		x = transform.x,
		y = transform.y,
		width = hero_w,
		height = hero_h,
		radius = card_radius,
		bg = "surface.raised",
		clip = true,
		translate_x = transform.translate_x,
		translate_y = transform.translate_y,
		scale = transform.scale,
		opacity = transform.opacity,
		z_index = transform.z_index,
		press_scale = 0.985,
		motion = card_motion,
		surface_effects = if transform.is_active then "card" else "none",
		on_press = ui.action("select_card", { index = index, path = entry.path }),
	}

	if not reduce_motion then
		card_props.transition = {
			opacity = 0.0,
			scale = 0.90,
			enter_spring = "glide",
			exit_spring = "snap",
		}
	end

	if not transform.is_active then
		card_props.shadow = {
			x = 0,
			y = 12,
			blur = 28,
			spread = 0,
			color = "#00000055",
		}
	end

	return ui.stack(card_props, children)
end

return Card
