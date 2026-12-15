"""The shared Qt connection panel for host packages.

The status area shows the Bridge's own snapshot, including why its connection
is retrying. A refused connection action is that action's result: it appears
beside the buttons until the next action, and polling never replaces it.
"""

from ..qt import resolve_qt

_qt = resolve_qt()
QtCore, QtWidgets = _qt.QtCore, _qt.QtWidgets


def connection_label(snapshot):
    return snapshot["connection"]["state"].replace("_", " ").title() if snapshot else "Stopped"


def connection_obstacle(snapshot):
    obstacle = snapshot["connection"].get("obstacle") if snapshot else None
    return obstacle["message"] if obstacle else None


class ConnectionPanel(QtWidgets.QDialog):
    def __init__(self, settings, snapshot, apply_settings, connect, disconnect, parent=None):
        super().__init__(parent)
        self._settings = settings
        self._connect = connect
        settings = settings()
        self._snapshot = snapshot
        self._apply_settings = apply_settings
        self._disconnect = disconnect
        self._action_error = None
        self.setWindowTitle("Flint Bridge")
        self.setMinimumWidth(480)

        layout = QtWidgets.QVBoxLayout(self)
        layout.setSizeConstraint(QtWidgets.QLayout.SetFixedSize)
        connection = QtWidgets.QGroupBox("Connection")
        connection_layout = QtWidgets.QFormLayout(connection)
        connection_layout.setLabelAlignment(QtCore.Qt.AlignLeft | QtCore.Qt.AlignVCenter)
        connection_layout.setHorizontalSpacing(12)
        self.status = QtWidgets.QLabel()
        self.active = QtWidgets.QLabel()
        connection_layout.addRow("Status", self.status)
        connection_layout.addRow("Active settings", self.active)
        self.pending = QtWidgets.QLabel("New settings will take effect on the next connection.")
        self.pending.setWordWrap(True)
        connection_layout.addRow(self.pending)
        layout.addWidget(connection)

        self.warning = QtWidgets.QFrame()
        self.warning.setFrameShape(QtWidgets.QFrame.StyledPanel)
        warning_layout = QtWidgets.QHBoxLayout(self.warning)
        warning_icon = QtWidgets.QLabel()
        icon = self.style().standardIcon(QtWidgets.QStyle.SP_MessageBoxWarning)
        warning_icon.setPixmap(icon.pixmap(20, 20))
        warning_layout.addWidget(warning_icon)
        self.warning_text = QtWidgets.QLabel()
        self.warning_text.setWordWrap(True)
        warning_layout.addWidget(self.warning_text, 1)
        layout.addWidget(self.warning)

        form = QtWidgets.QGroupBox("Settings")
        form_layout = QtWidgets.QFormLayout(form)
        form_layout.setLabelAlignment(QtCore.Qt.AlignLeft | QtCore.Qt.AlignVCenter)
        form_layout.setHorizontalSpacing(12)
        self.address = QtWidgets.QLineEdit(settings["address"])
        self.port = QtWidgets.QLineEdit("" if settings["port"] is None else str(settings["port"]))
        self.port.setPlaceholderText("This machine's port")
        self.name = QtWidgets.QLineEdit(settings["name"])
        self.token = QtWidgets.QLineEdit(settings["token"])
        self.token.setEchoMode(QtWidgets.QLineEdit.Password)
        self.token.setPlaceholderText("This machine's token")
        form_layout.addRow("Bridge address", self.address)
        form_layout.addRow("Bridge port", self.port)
        form_layout.addRow("Instance name", self.name)
        form_layout.addRow("Token", self.token)
        layout.addWidget(form)

        buttons = QtWidgets.QHBoxLayout()
        self.apply_button = QtWidgets.QPushButton("Apply")
        self.connection_button = QtWidgets.QPushButton()
        for button in (self.apply_button, self.connection_button):
            button.setSizePolicy(QtWidgets.QSizePolicy.Expanding, QtWidgets.QSizePolicy.Fixed)
            buttons.addWidget(button, 1)
        layout.addLayout(buttons)
        self.action_result = QtWidgets.QLabel()
        self.action_result.setWordWrap(True)
        self.action_result.setStyleSheet("color: #d9534f;")
        layout.addWidget(self.action_result)

        self.apply_button.clicked.connect(self.apply)
        self.connection_button.clicked.connect(self.toggle_connection)
        self.timer = QtCore.QTimer(self)
        self.timer.timeout.connect(self.refresh)
        self.timer.start(1000)
        self.refresh()

    def refresh(self):
        snapshot = self._snapshot()
        active = snapshot["settings"] if snapshot else None
        self.status.setText(connection_label(snapshot))
        if active:
            active_port = snapshot.get("resolved_port") or active.get("port")
            endpoint = "{}:{}".format(active["address"], active_port) if active_port else active["address"]
            self.active.setText("{} · {}".format(endpoint, active["name"]))
        else:
            self.active.setText("—")
        obstacle = connection_obstacle(snapshot)
        self.warning_text.setText(obstacle or "")
        self.warning.setVisible(bool(obstacle))
        self.action_result.setText(self._action_error or "")
        self.action_result.setVisible(bool(self._action_error))
        active_settings = None if active is None else {**active, "port": active.get("port")}
        self.pending.setVisible(bool(snapshot and self._settings() != active_settings))
        self.connection_button.setText("Disconnect" if snapshot else "Connect")
        self.connection_button.setEnabled(not (snapshot and snapshot["busy"]))

    def apply(self):
        try:
            if not self.address.text().strip() or not self.name.text().strip():
                raise ValueError("Address and instance name are required")
            raw_port = self.port.text().strip()
            if not raw_port:
                port = None
            else:
                try:
                    port = int(raw_port)
                except ValueError:
                    raise ValueError("Port must be between 1 and 65535") from None
                if port < 1 or port > 65535:
                    raise ValueError("Port must be between 1 and 65535")
            self._apply_settings(self.address.text(), port, self.name.text(), self.token.text().strip())
            self._action_error = None
        except Exception as problem:
            self._action_error = str(problem)
        self.refresh()

    def toggle_connection(self):
        try:
            if self._snapshot():
                if not self._disconnect():
                    raise RuntimeError("Bridge is still executing host code")
            else:
                self._connect()
            self._action_error = None
        except Exception as problem:
            self._action_error = str(problem)
        self.refresh()
