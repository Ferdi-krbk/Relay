"""System tray controller with instant-restore persistent Qt Quick window."""
from __future__ import annotations

from pathlib import Path

from PySide6.QtCore import QObject, QTimer, QUrl, Slot
from PySide6.QtGui import QAction, QBrush, QColor, QIcon, QPainter, QPen, QPixmap
from PySide6.QtQml import QQmlApplicationEngine
from PySide6.QtQuick import QQuickWindow
from PySide6.QtWidgets import QApplication, QMenu, QSystemTrayIcon

from relay.ui.viewmodel import RelayViewModel


def _build_badged_icon(base: QIcon, badge_hex: str | None) -> QIcon:
    """Return base icon or a crisp HiDPI status-badged variant for the system tray."""
    if not badge_hex:
        return base
    out = QIcon()
    for sz in (16, 24, 32, 48, 64):
        pm = base.pixmap(sz, sz)
        if pm.isNull():
            continue
        canvas = QPixmap(pm)
        painter = QPainter(canvas)
        painter.setRenderHint(QPainter.RenderHint.Antialiasing, True)
        dot_d = max(5, int(round(sz * 0.36)))
        ring_w = max(1, int(round(sz * 0.08)))
        x = sz - dot_d - max(1, ring_w // 2)
        y = sz - dot_d - max(1, ring_w // 2)
        painter.setPen(QPen(QColor("#161412"), ring_w))
        painter.setBrush(QBrush(QColor(badge_hex)))
        painter.drawEllipse(x, y, dot_d, dot_d)
        painter.end()
        out.addPixmap(canvas)
    return out if not out.isNull() else base


class TrayManager(QObject):
    """Owns the system tray icon and lazily creates/destroys the Qt Quick window."""

    def __init__(
        self,
        app: QApplication,
        viewmodel: RelayViewModel,
        qml_dir: Path,
        assets_dir: Path,
        icon: QIcon,
    ):
        super().__init__(app)
        self.app = app
        self.viewmodel = viewmodel
        self.qml_dir = qml_dir
        self.assets_dir = assets_dir
        self.icon = icon
        self._icon_idle = icon
        self._icon_connected = _build_badged_icon(icon, "#22A06B")
        self._icon_error = _build_badged_icon(icon, "#E54826")
        self._has_shown_intro = False
        self.window: QQuickWindow | None = None
        self.engine: QQmlApplicationEngine | None = None

        self.tray = QSystemTrayIcon(icon, self)
        self.menu = QMenu()

        open_action = QAction("Relay'i Aç", self.menu)
        open_action.triggered.connect(self.showWindow)
        self.menu.addAction(open_action)

        self._toggle_action = QAction("Bağlan", self.menu)
        self._toggle_action.triggered.connect(self.viewmodel.toggle)
        self.menu.addAction(self._toggle_action)

        self.menu.addSeparator()

        quit_keep = QAction("Çıkış (Bağlantıyı Koru)", self.menu)
        quit_keep.triggered.connect(app.quit)
        self.menu.addAction(quit_keep)

        quit_stop = QAction("Bağlantıyı Kes ve Çık", self.menu)
        quit_stop.triggered.connect(self._disconnect_and_quit)
        self.menu.addAction(quit_stop)

        last_tray_state: list[tuple[bool, bool, bool] | None] = [None]

        def _sync_menu() -> None:
            busy = viewmodel.busy
            connected = viewmodel.connected
            has_error = bool(viewmodel.error)
            state = (busy, connected, has_error)
            if state == last_tray_state[0]:
                return
            last_tray_state[0] = state
            self._toggle_action.setEnabled(not busy)
            self._toggle_action.setText("Bağlantıyı Kes" if connected else "Bağlan")
            quit_keep.setEnabled(not busy)
            quit_stop.setEnabled(not busy)
            if has_error:
                self.tray.setIcon(self._icon_error)
                state_txt = "Hata"
            elif connected:
                self.tray.setIcon(self._icon_connected)
                state_txt = "Bağlı"
            else:
                self.tray.setIcon(self._icon_idle)
                state_txt = "Hazır"
            self.tray.setToolTip(f"Relay ({state_txt}) — açmak için tıkla")

        viewmodel.changed.connect(_sync_menu)
        _sync_menu()

        self.tray.setContextMenu(self.menu)
        self.tray.activated.connect(self._on_activated)
        self.tray.show()
        app.aboutToQuit.connect(self.tray.hide)

    def _disconnect_and_quit(self) -> None:
        try:
            self.viewmodel.service.disable()
        except Exception:
            pass
        self.app.quit()

    def create_window(self) -> None:
        self.engine = QQmlApplicationEngine(self)
        self.engine.rootContext().setContextProperty("network", self.viewmodel)
        self.engine.rootContext().setContextProperty("desktop", self)
        self.engine.rootContext().setContextProperty("showIntro", not self._has_shown_intro)
        self.engine.rootContext().setContextProperty(
            "iconSource", QUrl.fromLocalFile(str(self.assets_dir / "relay-icon.png")).toString()
        )
        self.engine.load(QUrl.fromLocalFile(str(self.qml_dir / "Main.qml")))
        if not self.engine.rootObjects():
            raise RuntimeError("Relay arayüzü yüklenemedi.")
        root = self.engine.rootObjects()[0]
        if not isinstance(root, QQuickWindow):
            raise RuntimeError("Qt Quick penceresi oluşturulamadı.")
        self.window = root
        self.window.setIcon(self.icon)
        self._has_shown_intro = True

    @Slot()
    def hideWindow(self) -> None:
        if self.window is None:
            return
        if QSystemTrayIcon.isSystemTrayAvailable():
            self.window.hide()
            self.viewmodel.timer.setInterval(30000)
        else:
            self.window.showMinimized()

    @Slot()
    def showWindow(self) -> None:
        created = self.window is None
        if created:
            self.create_window()
        assert self.window is not None
        self.viewmodel.timer.setInterval(1000)
        self.window.showNormal()
        self.window.raise_()
        self.window.requestActivate()
        if not created:
            try:
                self.window.playOpen()
            except Exception:
                pass
        QTimer.singleShot(0, self.viewmodel.poll)

    def _on_activated(self, reason) -> None:
        if reason in (
            QSystemTrayIcon.ActivationReason.Trigger,
            QSystemTrayIcon.ActivationReason.DoubleClick,
        ):
            self.showWindow()
