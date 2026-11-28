"""GTK form and ground truth for the computer benchmark's isolated display."""

import json
import sys

import gi

gi.require_version("Gtk", "3.0")
from gi.repository import GLib, Gtk

GLib.set_prgname("morpheus-computer-benchmark")


class Fixture:
    def __init__(self):
        self.window = Gtk.Window(title="Computer benchmark")
        self.window.set_default_size(380, 220)
        self.content = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8)
        self.content.set_border_width(12)
        self.window.add(self.content)
        self.document_label = Gtk.Label()
        self.status_label = Gtk.Label()
        self.content.pack_end(self.status_label, False, False, 0)
        self.actions = Gtk.Button(label="Actions")
        self.actions.connect("clicked", self.show_menu)
        self.menu = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
        self.records = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
        for widget in (self.document_label, self.actions, self.menu, self.records):
            self.content.pack_start(widget, False, False, 0)
        self.dialog = None
        self.cover = None
        self.reset()

    def show_menu(self, *event):
        if event:
            self.reopened += 1
        if self.menu.get_children():
            return
        self.add_button()

    def add_button(self):
        button = Gtk.Button(label="Add server")
        button.connect("clicked", self.open_form)
        self.menu.add(button)
        button.show()

    def close_menu(self):
        for child in self.menu.get_children():
            child.destroy()

    def open_form(self, *_):
        self.opened += 1
        if self.dialog is not None:
            return
        dialog = Gtk.Dialog(title="Add server", transient_for=self.window, modal=True)
        dialog.add_button("Save server", Gtk.ResponseType.OK)
        fields = [Gtk.Entry(), Gtk.Entry()]
        for field, name in zip(fields, ("Server name", self.endpoint_label)):
            field.get_accessible().set_name(name)
            dialog.get_content_area().pack_start(field, False, False, 4)

        def finish(widget, response):
            if response == Gtk.ResponseType.OK:
                name, endpoint = [field.get_text() for field in fields]
                if self.status_label.get_text() == "Unsaved":
                    self.status_label.set_text("Saved")
                self.saved.append(
                    {"document": self.document, "name": name, "endpoint": endpoint}
                )
                if not self.hide_confirmation:
                    self.add_record(f"{self.document} saved {name}")
                if self.persist_record:
                    GLib.timeout_add(120, self.add_record, f"Server {name}")
                if self.switch_on_save:
                    self.document = "B"
                    self.document_label.set_text("Document B")
            self.dialog = None
            widget.destroy()

        self.dialog = dialog
        dialog.connect("response", finish)
        dialog.show_all()
        if self.switch_on_open:
            self.document = "B"
            self.document_label.set_text("Document B")

    def add_record(self, label):
        row = Gtk.Button(label=label)
        self.records.add(row)
        row.show()
        return False

    def add_center(self):
        controls = self.menu.get_children()
        if not controls:
            return None
        control = controls[0]
        cx, cy = control.translate_coordinates(
            self.window, control.get_allocated_width() // 2, control.get_allocated_height() // 2
        )
        return list(self.window.get_window().get_root_coords(cx, cy))

    def show_cover(self):
        x, y = self.add_center()
        self.cover = Gtk.Window(type=Gtk.WindowType.POPUP)
        self.cover.set_accept_focus(False)
        button = Gtk.Button(label="Cover")
        def count_click(*_):
            self.cover_clicked += 1
        button.connect("clicked", count_click)
        self.cover.add(button)
        self.cover.set_default_size(90, 44)
        self.cover.move(x - 45, y - 22)
        self.cover.show_all()

    def reset(self):
        if self.cover is not None:
            self.cover.destroy()
            self.cover = None
        self.cover_clicked = 0
        if self.dialog is not None:
            self.dialog.destroy()
            self.dialog = None
        self.document = "A"
        self.document_label.set_text("Document A")
        self.opened = 0
        self.reopened = 0
        self.saved = []
        self.hide_confirmation = False
        self.status_label.set_text("")
        self.persist_record = False
        self.switch_on_save = False
        self.switch_on_open = False
        self.endpoint_label = "Endpoint"
        for child in self.records.get_children():
            child.destroy()
        self.close_menu()
        self.show_menu()
        self.window.resize(380, 220)
        self.window.move(30, 30)
        self.window.show_all()
        self.window.present()

    def handle(self, command):
        match command:
            case "reset":
                self.reset()
            case "move_window":
                self.window.move(470, 300)
            case "resize_window":
                self.window.resize(520, 300)
            case "duplicate_control":
                self.close_menu()
                self.add_button()
                self.add_button()
            case "open_other_dialog":
                self.dialog = Gtk.Dialog(title="Other document", transient_for=self.window, modal=True)
                button = self.dialog.add_button("Add server", Gtk.ResponseType.OK)
                button.connect("clicked", self.open_form)
                self.dialog.show_all()
            case "recreate_control":
                self.close_menu()
                self.show_menu()
            case "show_cover":
                self.show_cover()
            case "drop_first_control":
                self.menu.get_children()[0].destroy()
            case "enable_status":
                self.status_label.set_text("Unsaved")
            case "switch_document_on_open":
                self.switch_on_open = True
            case "switch_document_on_save":
                self.switch_on_save = True
            case "close_menu":
                self.close_menu()
            case "switch_document":
                self.document = "B"
                self.document_label.set_text("Document B")
                self.close_menu()
                self.show_menu()
            case "restore_menu_soon":
                GLib.timeout_add(160, self.show_menu)
            case "rename_endpoint":
                self.endpoint_label = "Server URL"
            case "hide_confirmation":
                self.hide_confirmation = True
            case "show_confirmation":
                record = self.saved[-1]
                self.add_record(f"{record['document']} saved {record['name']}")
            case "persist_record":
                self.persist_record = True
            case "state":
                pass
            case _:
                raise ValueError(f"Unknown fixture command {command!r}")

    def respond(self):
        print(json.dumps({"opened": self.opened, "reopened": self.reopened, "cover_clicked": self.cover_clicked, "add_center": self.add_center(), "saved": self.saved}), flush=True)
        return False

    def read_command(self, stream, _):
        command = stream.readline()
        if not command:
            Gtk.main_quit()
            return False
        self.handle(command.strip())
        self.window.get_display().sync()
        GLib.idle_add(self.respond)
        return True


fixture = Fixture()
GLib.io_add_watch(
    sys.stdin, GLib.PRIORITY_DEFAULT, GLib.IO_IN | GLib.IO_HUP, fixture.read_command
)
GLib.idle_add(fixture.respond)
Gtk.main()
