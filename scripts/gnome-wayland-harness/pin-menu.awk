# Check only events after the click boundary. A successful GDK request alone
# does not prove Mutter took the keyboard grab for its window menu.
NR <= before { next }
/xdg_toplevel[@#][0-9]+\.show_window_menu\(/ { print; request = 1; next }
/^interaction: always-on-top=/ {
    print
    pin = request && $0 == "interaction: always-on-top=window-menu"
    next
}
pin && /wl_keyboard[@#][0-9]+\.leave\(/ { print; grabbed = 1; exit }
END { exit !grabbed }
