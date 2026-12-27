--!strict
-- SPDX-License-Identifier: MIT

export type ClockMode = "date_time" | "time_only" | "iso_date_time"
export type WeekStartDay = "monday" | "sunday"

export type ClockConfig = {
	show_date: boolean,
	show_seconds: boolean,
	format: string,
	week_start_day: WeekStartDay,
	show_iso_weeks: boolean,
	show_year_progress: boolean,
	world_clocks: { string },
}

export type ClockData = {
	time_short: string,
	time_seconds: string,
	date_short: string,
	date_iso: string,
	unix_seconds: number,
}

export type CivilDate = {
	year: number,
	month: number,
	day: number,
}

export type WorldClockEntry = {
	zone: string,
	label: string,
	time_text: string,
	badge_text: string,
	offset_secs: number,
	day_delta: number,
}

export type ClockState = {
	config: ClockConfig,
	mode: ClockMode,
	snapshot: ClockData,
	today: CivilDate,
	view_year: number,
	view_month: number,
	custom_formatted: string?,
	timer_id: string?,
	timer_step_ms: number,
	panel_open: boolean,
	panel_open_by_monitor: { [string]: boolean },
	last_rendered_fingerprint: string?,
}

local Panel = {}

local WEEKDAY_FULL: { string } = {
	"Sunday",
	"Monday",
	"Tuesday",
	"Wednesday",
	"Thursday",
	"Friday",
	"Saturday",
}

local MONTH_FULL: { string } = {
	"January",
	"February",
	"March",
	"April",
	"May",
	"June",
	"July",
	"August",
	"September",
	"October",
	"November",
	"December",
}

local DAYS_PER_MONTH: { number } = { 31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31 }

local WEEKDAY_SHORT_MON: { string } = { "Mo", "Tu", "We", "Th", "Fr", "Sa", "Su" }
local WEEKDAY_SHORT_SUN: { string } = { "Su", "Mo", "Tu", "We", "Th", "Fr", "Sa" }

-- Pure Howard Hinnant Gregorian proleptic civil-date math (zero external dependencies)

function Panel.is_leap_year(year: number): boolean
	return (year % 4 == 0 and year % 100 ~= 0) or (year % 400 == 0)
end

function Panel.days_in_year(year: number): number
	return if Panel.is_leap_year(year) then 366 else 365
end

function Panel.days_in_month(year: number, month: number): number
	if month == 2 and Panel.is_leap_year(year) then
		return 29
	end
	return DAYS_PER_MONTH[month] or 30
end

function Panel.days_from_civil(y: number, m: number, d: number): number
	local yr = if m <= 2 then y - 1 else y
	local era = math.floor(yr / 400)
	local yoe = yr - era * 400
	local mp = if m > 2 then m - 3 else m + 9
	local doy = math.floor((153 * mp + 2) / 5) + d - 1
	local doe = yoe * 365 + math.floor(yoe / 4) - math.floor(yoe / 100) + doy
	return era * 146097 + doe - 719468
end

function Panel.civil_from_days(z: number): (number, number, number)
	local z2 = z + 719468
	local era = math.floor(z2 / 146097)
	local doe = z2 - era * 146097
	local yoe = math.floor(
		(doe - math.floor(doe / 1460) + math.floor(doe / 36524) - math.floor(doe / 146096)) / 365
	)
	local y = yoe + era * 400
	local doy = doe - (365 * yoe + math.floor(yoe / 4) - math.floor(yoe / 100))
	local mp = math.floor((5 * doy + 2) / 153)
	local d = doy - math.floor((153 * mp + 2) / 5) + 1
	local m = if mp < 10 then mp + 3 else mp - 9
	if m <= 2 then
		y += 1
	end
	return y, m, d
end

-- Returns 0=Sunday .. 6=Saturday
function Panel.day_of_week(y: number, m: number, d: number): number
	local z = Panel.days_from_civil(y, m, d)
	return (z + 4) % 7
end

-- Returns ISO-8601 week number (1..53)
function Panel.iso_week_number(y: number, m: number, d: number): number
	local z = Panel.days_from_civil(y, m, d)
	local mon_dow = (z + 3) % 7 -- Monday=0 .. Sunday=6
	local thu_z = z + (3 - mon_dow)
	local thu_y = Panel.civil_from_days(thu_z)
	local thu_doy = thu_z - Panel.days_from_civil(thu_y, 1, 1) + 1
	return math.floor((thu_doy - 1) / 7) + 1
end

function Panel.month_name(m: number): string
	return MONTH_FULL[m] or ""
end

function Panel.weekday_name(sun0_dow: number): string
	return WEEKDAY_FULL[sun0_dow + 1] or ""
end

local function city_label_for_zone(zone: string): string
	local trimmed = string.match(zone, "^%s*(.-)%s*$") or zone
	local slash_tail = string.match(trimmed, "([^/]+)$") or trimmed
	local cleaned = string.gsub(slash_tail, "_", " ")
	return cleaned
end

local function parse_offset_secs(res: any): number?
	if type(res) == "number" and res == res and math.abs(res) < 86400 then
		return math.floor(res)
	end
	if type(res) == "table" then
		local res_tbl: { [string]: any } = res :: any
		local candidate = res_tbl.utc_offset_secs
		if type(candidate) ~= "number" then
			candidate = res_tbl.offset_secs
		end
		if type(candidate) ~= "number" then
			candidate = res_tbl.offset
		end
		if type(candidate) == "number" and candidate == candidate and math.abs(candidate) < 86400 then
			return math.floor(candidate)
		end
	end
	return nil
end

local function format_utc_offset(offset_secs: number): string
	if offset_secs == 0 then
		return "+0h"
	end
	local sign = if offset_secs > 0 then "+" else "-"
	local abs_secs = math.abs(offset_secs)
	local hours = math.floor(abs_secs / 3600)
	local mins = math.floor((abs_secs % 3600) / 60)
	if mins == 0 then
		return string.format("%s%dh", sign, hours)
	end
	return string.format("%s%dh%02d", sign, hours, mins)
end

local function resolve_world_clocks(state: ClockState, today_z: number): { WorldClockEntry }
	local entries: { WorldClockEntry } = {}
	if #state.config.world_clocks == 0 then
		return entries
	end

	local now_unix = state.snapshot.unix_seconds
	local show_seconds = state.config.show_seconds

	for _, raw_zone in ipairs(state.config.world_clocks) do
		local zone = string.match(raw_zone, "^%s*(.-)%s*$") or ""
		if zone ~= "" then
			local params: JsonObject = {
				zone = zone,
				unix_secs = now_unix,
			}
			local ok, res = pcall(shell.tz.offset, params)
			if ok then
				local offset_secs = parse_offset_secs(res)
				if offset_secs ~= nil then
					local target_sec = now_unix + offset_secs
					local target_day = math.floor(target_sec / 86400)
					local sod = target_sec - target_day * 86400
					local hh = math.floor(sod / 3600)
					local mm = math.floor((sod % 3600) / 60)
					local ss = sod % 60
					local time_text = if show_seconds
						then string.format("%02d:%02d:%02d", hh, mm, ss)
						else string.format("%02d:%02d", hh, mm)

					local day_delta = target_day - today_z
					local badge = format_utc_offset(offset_secs)
					if day_delta == 1 then
						badge = badge .. " · Tomorrow"
					elseif day_delta == -1 then
						badge = badge .. " · Yesterday"
					elseif day_delta > 1 then
						badge = string.format("%s · +%dd", badge, day_delta)
					elseif day_delta < -1 then
						badge = string.format("%s · %dd", badge, day_delta)
					end

					table.insert(entries, {
						zone = zone,
						label = city_label_for_zone(zone),
						time_text = time_text,
						badge_text = badge,
						offset_secs = offset_secs,
						day_delta = day_delta,
					})
				end
			end
		end
	end

	return entries
end

local function render_world_clocks_section(entries: { WorldClockEntry }): ViewNode
	local rows: { ViewNode } = {
		ui.section_header({
			key = "clock-world-clocks-header",
			title = "World Clocks",
		}),
	}

	for idx, entry in ipairs(entries) do
		table.insert(
			rows,
			ui.row({
				key = "clock-world-row-" .. tostring(idx),
				justify = "space-between",
				align = "center",
				padding = { v = 6, h = 10 },
				bg = "surface.raised",
				border_color = "border.muted",
				border_width = 1,
				radius = 6,
				tooltip = entry.zone,
			}, {
				ui.col({ gap = 2, flex = 1 }, {
					ui.text(entry.label, {
						key = "clock-world-label-" .. tostring(idx),
						font_size = 12,
						font_weight = "medium",
						color = "text.strong",
						ellipsize = true,
					}),
					ui.text(entry.badge_text, {
						key = "clock-world-badge-" .. tostring(idx),
						font_size = 10,
						color = "text.muted",
					}),
				}),
				ui.text(entry.time_text, {
					key = "clock-world-time-" .. tostring(idx),
					font_size = 14,
					font_weight = "semibold",
					color = "text.strong",
					align = "right",
				}),
			})
		)
	end

	return ui.col({
		key = "clock-world-clocks",
		gap = 6,
	}, rows)
end

-- Ghost buttons use compact typography; the chevrons need their own 18px label.
local function month_arrow(direction: "prev" | "next", glyph: string, tooltip: string, font_scale: number): ViewNode
	local size = 30
	-- Rune uses a 1.25em line box and applies the panel scale after layout props.
	local font_size = math.min(18, size / (1.25 * font_scale))
	return ui.box({
		key = "clock-" .. direction .. "-month",
		width = size,
		height = size,
		radius = 6,
		hover_bg = "bg.hover",
		press_scale = 0.94,
		align = "center",
		justify = "center",
		tooltip = tooltip,
		on_press = direction .. "_month",
	}, {
		ui.text(glyph, { font_size = font_size }),
	})
end

function Panel.render(state: ClockState, panel_ctx: PanelCtx): ViewNode
	local today = state.today
	local today_z = Panel.days_from_civil(today.year, today.month, today.day)
	local today_sun_dow = Panel.day_of_week(today.year, today.month, today.day)
	local today_iso_week = Panel.iso_week_number(today.year, today.month, today.day)
	local today_doy = today_z - Panel.days_from_civil(today.year, 1, 1) + 1
	local year_total = Panel.days_in_year(today.year)
	local year_fraction = math.max(0, math.min(1, (today_doy - 1) / year_total))
	local year_pct = math.floor(year_fraction * 100 + 0.5)

	local hero_title = string.format(
		"%s, %02d %s %04d",
		Panel.weekday_name(today_sun_dow),
		today.day,
		Panel.month_name(today.month),
		today.year
	)
	local hero_subtitle = string.format("Week %d · Day %d of %d", today_iso_week, today_doy, year_total)

	local subtitle_children: { ViewNode } = {
		ui.text(hero_subtitle, {
			key = "clock-panel-hero-subtitle",
			font_size = 11.5,
			color = "text.muted",
			flex = 1,
		}),
	}
	if state.config.show_year_progress then
		table.insert(
			subtitle_children,
			ui.text(string.format("%d%%", year_pct), {
				key = "clock-year-progress-pct",
				font_size = 11.5,
				font_weight = "semibold",
				color = "text.strong",
				align = "right",
			})
		)
	end

	local hero_heading = ui.col({
		key = "clock-panel-hero-heading",
		gap = 6,
	}, {
		ui.text(hero_title, {
			key = "clock-panel-hero-title",
			font_size = 16,
			font_weight = "bold",
			color = "text.strong",
			wrap = true,
		}),
		ui.row({
			key = "clock-year-progress-header",
			justify = "space-between",
			align = "center",
			gap = 8,
		}, subtitle_children),
	})

	local hero_children: { ViewNode } = { hero_heading }
	if state.config.show_year_progress then
		table.insert(
			hero_children,
			ui.progress({
				key = "clock-year-progress",
				fraction = year_fraction,
				height = 6,
				color = "accent",
			})
		)
	end

	local hero = ui.col({
		key = "clock-panel-hero",
		gap = 16,
		tooltip = "Click to jump back to today (t)",
		on_press = "jump_today",
	}, hero_children)

	local sections: { ViewNode } = { hero, ui.separator() }

	-- Month navigation row
	local month_title = string.format("%s %04d", Panel.month_name(state.view_month), state.view_year)
	local nav_row = ui.row({
		key = "clock-month-nav",
		justify = "space-between",
		align = "center",
	}, {
		month_arrow("prev", "‹", "Previous month (h / [ / Left)", panel_ctx.font_scale),
		ui.box({
			key = "clock-month-title",
			padding = { v = 4, h = 10 },
			radius = 6,
			hover_bg = "bg.hover",
			align = "center",
			justify = "center",
			tooltip = "Jump to today (t)",
			on_press = "jump_today",
		}, {
			ui.text(month_title, {
				key = "clock-month-title-text",
				font_size = 15,
				font_weight = "semibold",
				color = "text.strong",
				align = "center",
			}),
		}),
		month_arrow("next", "›", "Next month (l / ] / Right)", panel_ctx.font_scale),
	})
	table.insert(sections, nav_row)

	-- Fixed 6x7 month grid with optional leading ISO week column separated by a hairline
	local start_sunday = state.config.week_start_day == "sunday"
	local show_iso_weeks = state.config.show_iso_weeks
	local day_headers = if start_sunday then WEEKDAY_SHORT_SUN else WEEKDAY_SHORT_MON
	local font_scale = if type(panel_ctx.font_scale) == "number" and panel_ctx.font_scale > 0
		then panel_ctx.font_scale
		else 1.0
	local week_col_w = math.max(32, math.floor(32 * font_scale + 0.5))

	local dow_cells: { ViewNode } = {}
	for idx, label in ipairs(day_headers) do
		table.insert(
			dow_cells,
			ui.box({
				key = "clock-dow-" .. tostring(idx),
				flex = 1,
				height = 24,
				align = "center",
				justify = "center",
			}, {
				ui.text(label, {
					font_size = 11.5,
					font_weight = "semibold",
					color = "text.base",
					align = "center",
				}),
			})
		)
	end

	local first_z = Panel.days_from_civil(state.view_year, state.view_month, 1)
	local leading = if start_sunday then (first_z + 4) % 7 else (first_z + 3) % 7
	local grid_start_z = first_z - leading

	local week_cells: { ViewNode } = {}
	local day_cells: { ViewNode } = {}
	for row = 0, 5 do
		local row_start_z = grid_start_z + row * 7
		if show_iso_weeks then
			-- Thursday of the row determines the ISO-8601 week number (offset 3 from Mon, 4 from Sun)
			local thu_z = row_start_z + (if start_sunday then 4 else 3)
			local thu_y, thu_m, thu_d = Panel.civil_from_days(thu_z)
			local iso_w = Panel.iso_week_number(thu_y, thu_m, thu_d)

			table.insert(
				week_cells,
				ui.box({
					key = "clock-iso-w-" .. tostring(row),
					width = week_col_w,
					height = 34,
					align = "center",
					justify = "center",
				}, {
					ui.text(string.format("%02d", iso_w), {
						font_size = 11,
						color = "text.muted",
						align = "center",
					}),
				})
			)
		end

		for col = 0, 6 do
			local cell_z = row_start_z + col
			local cy, cm, cd = Panel.civil_from_days(cell_z)
			local is_current_month = (cm == state.view_month and cy == state.view_year)
			local is_today = (cy == today.year and cm == today.month and cd == today.day)

			local cell_props: ContainerProps = {
				key = string.format("clock-day-%04d-%02d-%02d", cy, cm, cd),
				flex = 1,
				height = 34,
				radius = 6,
				align = "center",
				justify = "center",
			}

			local text_props: TextProps = {
				font_size = 13,
				font_weight = if is_today then "bold" else "normal",
				align = "center",
			}

			if is_today then
				cell_props.bg = "accent"
				text_props.color = "text.inverse"
			elseif not is_current_month then
				text_props.color = "text.muted"
			else
				text_props.color = "text.strong"
			end

			table.insert(
				day_cells,
				ui.box(cell_props, {
					ui.text(tostring(cd), text_props),
				})
			)
		end
	end

	local day_grid = ui.grid({
		key = "clock-calendar-grid",
		columns = 7,
		row_gap = 6,
		col_gap = 4,
		flex = 1,
	}, day_cells)

	local dow_row = ui.row({
		key = "clock-dow-row",
		gap = 4,
		align = "center",
		flex = 1,
	}, dow_cells)

	local calendar_block: ViewNode
	if show_iso_weeks then
		local week_header = ui.box({
			key = "clock-week-header",
			width = week_col_w,
			height = 24,
			radius = 4,
			hover_bg = "bg.hover",
			align = "center",
			justify = "center",
			tooltip = "Toggle week start (Monday / Sunday)",
			on_press = "toggle_week_start",
		}, {
			ui.text("W", {
				font_size = 11.5,
				font_weight = "bold",
				color = "text.base",
				align = "center",
			}),
		})
		calendar_block = ui.col({
			key = "clock-calendar-block",
			gap = 4,
		}, {
			ui.row({
				key = "clock-calendar-header-row",
				gap = 8,
				align = "center",
			}, {
				week_header,
				ui.box({ width = 1 }),
				dow_row,
			}),
			ui.row({
				key = "clock-calendar-body-row",
				gap = 8,
				align = "stretch",
			}, {
				ui.col({
					key = "clock-week-col",
					width = week_col_w,
					gap = 6,
				}, week_cells),
				ui.box({
					key = "clock-week-divider",
					width = 1,
					bg = "border.base",
				}),
				day_grid,
			}),
		})
	else
		calendar_block = ui.col({
			key = "clock-calendar-block",
			gap = 4,
		}, {
			dow_row,
			day_grid,
		})
	end
	table.insert(sections, calendar_block)

	-- Optional World Clocks section (only when world_clocks is non-empty and at least one zone resolves)
	if #state.config.world_clocks > 0 then
		local world_entries = resolve_world_clocks(state, today_z)
		if #world_entries > 0 then
			table.insert(sections, ui.separator())
			table.insert(sections, render_world_clocks_section(world_entries))
		end
	end

	return ui.col({
		key = "kylver.clock.panel",
		gap = 12,
		padding = { v = 2, h = 2 },
		on_key = "panel_key",
		on_wheel = "panel_wheel",
	}, sections)
end

return Panel
