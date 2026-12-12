import os

app = defines["app"]
name = os.path.basename(app)

files = [app]
symlinks = {"Applications": "/Applications"}
icon = defines["icon"]
background = defines["background"]
format = "ULFO"
window_rect = ((200, 160), (640, 400))
icon_size = 128
text_size = 13
icon_locations = {name: (160, 200), "Applications": (480, 200)}
show_status_bar = False
show_tab_view = False
show_toolbar = False
show_pathbar = False
show_sidebar = False
