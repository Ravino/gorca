#!/usr/bin/python3
"""Qt5 parity fixture (M21 S-17 R4, V-Q1): same widget set as the GTK fixtures."""
import os
import sys

os.environ.setdefault("QT_LINUX_ACCESSIBILITY_ALWAYS_ON", "1")
os.environ.setdefault("QT_QPA_PLATFORM", "wayland")

from PyQt5.QtWidgets import (  # noqa: E402
    QApplication,
    QCheckBox,
    QLabel,
    QLineEdit,
    QPushButton,
    QTextEdit,
    QVBoxLayout,
    QWidget,
)

title = sys.argv[1] if len(sys.argv) > 1 else "Parity Qt5"
app = QApplication(sys.argv)
w = QWidget()
w.setWindowTitle(title)
w.resize(520, 420)
lay = QVBoxLayout(w)
head = QLabel("Parity heading")
first = QLabel("first visible line")
entry = QLineEdit("alpha bravo")
entry.setAccessibleName("Name entry")
notes = QTextEdit()
notes.setPlainText("alpha bravo\ncharlie delta\necho foxtrot\n")
notes.setAccessibleName("Notes text")
button = QPushButton("Activate me")
status = QLabel("status idle")


def on_click():
    import time
    print("CLICK %.6f" % time.monotonic(), flush=True)
    status.setText("status clicked")
    w.setWindowTitle(title + " Activated")


button.clicked.connect(on_click)
check = QCheckBox("Option check")
last = QLabel("last visible line")
for x in (head, first, entry, notes, button, status, check, last):
    lay.addWidget(x)
w.show()
entry.setFocus()
sys.exit(app.exec_())
