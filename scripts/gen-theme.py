#!/usr/bin/env python3
# Generates app/themes/notepadpro.json (the default light/dark pair).
# Usage: python3 scripts/gen-theme.py app/themes/notepadpro.json
import json, sys
def theme(name, mode, p):
    c = {
      "background": p["bg"], "foreground": p["fg"], "border": p["border"], "input.border": p["input_border"],
      "ring": p["accent"], "caret": p["caret"], "overlay": p["overlay"], "window.border": p["border"],
      "muted.background": p["muted_bg"], "muted.foreground": p["muted_fg"],
      "accent.background": p["hover"], "accent.foreground": p["fg_strong"],
      "secondary.background": p["secondary"], "secondary.hover.background": p["hover"],
      "secondary.active.background": p["active"], "secondary.foreground": p["fg"],
      "primary.background": p["accent"], "primary.hover.background": p["accent_hover"],
      "primary.active.background": p["accent_active"], "primary.foreground": p["on_accent"],
      "popover.background": p["popover"], "popover.foreground": p["fg"],
      "list.background": p["bg"], "list.hover.background": p["hover"],
      "list.active.background": p["accent"] + p["sel_alpha"], "list.active.border": p["accent"],
      "list.even.background": p["bg"], "list.head.background": p["chrome"],
      "selection.background": p["accent"] + p["selection_alpha"],
      "scrollbar.background": p["bg"] + "00", "scrollbar.thumb.background": p["thumb"],
      "scrollbar.thumb.hover.background": p["thumb_hover"],
      "sidebar.background": p["chrome"], "sidebar.foreground": p["fg_soft"],
      "sidebar.accent.background": p["active"], "sidebar.accent.foreground": p["fg_strong"],
      "sidebar.border": p["border"], "sidebar.primary.background": p["accent"],
      "sidebar.primary.foreground": p["on_accent"],
      "tab_bar.background": p["chrome"], "tab.background": p["chrome"] + "00",
      "tab.active.background": p["bg"], "tab.foreground": p["muted_fg"],
      "tab.active.foreground": p["fg_strong"], "tab_bar.segmented.background": p["secondary"],
      "title_bar.background": p["chrome"], "title_bar.border": p["border"],
      "status_bar.background": p["chrome"], "status_bar.border": p["border"],
      "link": p["accent"], "link.hover": p["accent_hover"], "link.active": p["accent_active"],
      "danger.background": p["red"], "danger.hover.background": p["red"], "danger.active.background": p["red"],
      "danger.foreground": p["on_accent"],
      "warning.background": p["yellow"], "warning.hover.background": p["yellow"], "warning.active.background": p["yellow"],
      "warning.foreground": p["on_accent"],
      "success.background": p["green"], "success.hover.background": p["green"], "success.active.background": p["green"],
      "success.foreground": p["on_accent"],
      "info.background": p["accent"], "info.hover.background": p["accent_hover"], "info.active.background": p["accent_active"],
      "info.foreground": p["on_accent"],
      "switch.background": p["thumb"], "progress.bar.background": p["accent"],
      "skeleton.background": p["secondary"], "drag.border": p["accent"], "drop_target.background": p["accent"] + "22",
      "table.background": p["bg"], "table.head.background": p["chrome"], "table.row.border": p["border"],
      "table.hover.background": p["hover"], "table.active.background": p["accent"] + p["sel_alpha"],
      "table.active.border": p["accent"],
      "description_list.label.background": p["chrome"], "description_list.label.foreground": p["muted_fg"],
      "group_box.background": p["chrome"], "group_box.foreground": p["fg"],
    }
    for k in ["red", "green", "yellow", "blue", "cyan", "magenta"]:
        c["base." + k] = p[k]
        c["base." + k + ".light"] = p[k + "_light"]
    s = p["syntax"]
    syntax = {
      "property": {"color": s["key"]}, "string": {"color": s["string"]}, "string.escape": {"color": s["escape"]},
      "string.special": {"color": s["string"]}, "string.special.symbol": {"color": s["string"]}, "string.regex": {"color": s["escape"]},
      "number": {"color": s["number"]}, "boolean": {"color": s["literal"]}, "constant": {"color": s["literal"]},
      "keyword": {"color": s["keyword"]}, "comment": {"color": s["comment"], "font_style": "italic"},
      "comment.doc": {"color": s["comment"], "font_style": "italic"},
      "tag": {"color": s["tag"]}, "attribute": {"color": s["attr"]}, "type": {"color": s["type"]},
      "constructor": {"color": s["type"]}, "function": {"color": s["function"]},
      "variable.special": {"color": s["literal"]}, "embedded": {"color": p["fg"]},
      "title": {"color": s["key"], "font_weight": 600}, "emphasis": {"font_style": "italic"},
      "emphasis.strong": {"font_weight": 700}, "link_text": {"color": p["accent"]}, "link_uri": {"color": p["accent"]},
      "text.literal": {"color": s["string"]}, "text.code.span": {"color": s["string"]},
    }
    h = {
      "editor.background": p["bg"], "editor.foreground": p["fg"], "editor.active_line.background": p["active_line"],
      "editor.line_number": p["line_number"], "editor.active_line_number": p["fg_soft"], "editor.invisible": p["invisible"],
      "created": p["green"], "created.background": p["green_light"], "deleted": p["red"], "deleted.background": p["red_light"],
      "modified": p["yellow"], "modified.background": p["yellow_light"], "conflict": p["yellow"],
      # Squiggles under problems in the editor (without these they were transparent).
      "error": p["red"], "warning": p["yellow"], "info": p["accent"], "success": p["green"],
      "error.background": p["red_light"], "error.border": p["red"], "warning.background": p["yellow_light"],
      "warning.border": p["yellow"], "info.background": p["blue_light"], "info.border": p["accent"],
      "success.background": p["green_light"], "hint": p["muted_fg"], "hint.background": p["muted_bg"],
      "hint.border": p["border"], "hidden": p["muted_fg"], "predictive": p["muted_fg"],
      "syntax": syntax,
    }
    return {"name": name, "mode": mode, "radius": 6, "radius.lg": 8, "colors": c, "highlight": h}

light = dict(
  bg="#FCFBF9", fg="#2A2F36", fg_strong="#15191E", fg_soft="#4A5058", chrome="#F3F1ED", border="#E4E0D9",
  input_border="#D7D2CA", muted_bg="#EFECE7", muted_fg="#7C8189", secondary="#ECE9E3", hover="#E8E4DD",
  active="#E1DCD4", popover="#FFFFFF", thumb="#CFCAC2", thumb_hover="#B8B2A9", caret="#2E63D6",
  overlay="#15191E33", accent="#2E63D6", accent_hover="#2858BF", accent_active="#224EAA", on_accent="#FFFFFF",
  sel_alpha="14", selection_alpha="2E", active_line="#F4F2EE", line_number="#B5B0A8", invisible="#D9D4CC",
  red="#C2372D", red_light="#FBEAE8", green="#2C7D53", green_light="#E5F2EA", yellow="#A66C12", yellow_light="#FAF0DC",
  blue="#2E63D6", blue_light="#E6EDFB", cyan="#0F7782", cyan_light="#E0F1F2", magenta="#8E3D9E", magenta_light="#F3E7F5",
  syntax=dict(key="#1D58B8", string="#2C7D53", escape="#0F7782", number="#B4501F", literal="#8E3D9E",
              keyword="#8E3D9E", comment="#8E939A", tag="#1D58B8", attr="#8A5A0B", type="#0F7782", function="#8A5A0B"),
)
dark = dict(
  bg="#17191E", fg="#D3D7DE", fg_strong="#EEF0F3", fg_soft="#AAB1BB", chrome="#111317", border="#262A31",
  input_border="#323741", muted_bg="#1D2026", muted_fg="#7E8691", secondary="#1E2128", hover="#242830",
  active="#2B3039", popover="#1C1F25", thumb="#353A44", thumb_hover="#464C57", caret="#7DB0FF",
  overlay="#00000066", accent="#4F8EF7", accent_hover="#62A0FF", accent_active="#3F7EE6", on_accent="#FFFFFF",
  sel_alpha="24", selection_alpha="44", active_line="#1C1F25", line_number="#4A505B", invisible="#363B45",
  red="#E5534B", red_light="#3A1F20", green="#46B866", green_light="#182E1F", yellow="#D6A23A", yellow_light="#3A2F16",
  blue="#4F8EF7", blue_light="#1A2A45", cyan="#3EC2CC", cyan_light="#13313A", magenta="#C384E8", magenta_light="#30203B",
  syntax=dict(key="#82B6FF", string="#93D3A2", escape="#5FCFD7", number="#F0A56C", literal="#D1A3F5",
              keyword="#D1A3F5", comment="#6C7480", tag="#82B6FF", attr="#E6C07B", type="#5FCFD7", function="#E6C07B"),
)
doc = {
  "$schema": "https://github.com/longbridge/gpui-kit/raw/refs/heads/main/.theme-schema.json",
  "name": "NotePad Pro", "author": "NotePad Pro",
  "themes": [theme("NotePad Pro Light", "light", light), theme("NotePad Pro Dark", "dark", dark)],
}
json.dump(doc, open(sys.argv[1], "w"), indent=2)
print("ok")
