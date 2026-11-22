"""Optional GTK3 layer-shell warning; never request keyboard focus."""
import math
from time import monotonic


def confirm(seconds, moves):
    import gi
    gi.require_version('Gtk', '3.0')
    gi.require_version('GtkLayerShell', '0.1')
    from gi.repository import GLib, Gtk, GtkLayerShell as Layer

    if seconds < 1 or not Layer.is_supported():
        raise RuntimeError('a positive countdown and Wayland layer-shell are required')
    window = Gtk.Window(title='Column drift rehearsal')
    Layer.init_for_window(window)
    Layer.set_namespace(window, 'zk-drift-rehearsal')
    Layer.set_layer(window, Layer.Layer.OVERLAY)
    Layer.set_keyboard_mode(window, Layer.KeyboardMode.NONE)
    box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8)
    box.set_border_width(16)
    label = Gtk.Label()
    cancel = Gtk.Button(label='Cancel rehearsal')
    box.add(label)
    box.add(cancel)
    window.add(box)
    expired = False
    cancel.connect('clicked', lambda *_: window.destroy())
    window.connect('destroy', lambda *_: Gtk.main_quit())

    def mapped(*_):
        deadline = monotonic() + seconds

        def tick():
            nonlocal expired
            remaining = math.ceil(deadline - monotonic())
            label.set_text(f'Rehearse {moves} column moves in {remaining}…')
            if remaining <= 0:
                expired = True
                window.destroy()
            return not expired
        tick()
        GLib.timeout_add(100, tick)
    window.connect('map', mapped)
    window.show_all()
    Gtk.main()
    return expired
