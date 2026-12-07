#!/usr/bin/env python3
# batch-studio — настольное приложение выпуска тиража GeoCoin Parts.
#
# Вызов provision (генерация батча) и labelgen (печать этикеток) через
# QProcess; вывод — units.csv / batch.json / secrets.tsv / labels.pdf /
# print-manifest.csv. Секреты никогда не покидают рабочую машину.
#
# Запуск:  python3 batch-studio.py [рабочий-каталог]
#          (по умолчанию ../.. — корень geocoin-parts)

import json
import os
import shlex
import shutil
import stat
import subprocess
import sys
import tempfile
import webbrowser
from pathlib import Path

from PySide6.QtCore import QProcess, Qt
from PySide6.QtGui import QFont, QFontDatabase, QIcon, QPixmap
from PySide6.QtWidgets import (
    QApplication, QCheckBox, QComboBox, QFileDialog, QFrame, QGridLayout,
    QHBoxLayout, QLabel, QLineEdit, QMessageBox, QPlainTextEdit,
    QPushButton, QScrollArea, QSpinBox, QToolButton, QVBoxLayout, QWidget,
)

APP = Path(__file__).resolve()
ROOT = APP.parent
BIN = ROOT / "bin"
ASSETS = Path(os.environ.get(
    "BATCH_STUDIO_ASSETS",
    str(ROOT.parent.parent / "services/backend/internal/api/web/assets"),
)).resolve()
DEFAULT_OUT = ROOT.parent.parent / "provisioning-out"
DEFAULT_URL = "https://check.geocoin.network/u/{unit}"
CONF_DIR = Path(os.environ.get("XDG_CONFIG_HOME", Path.home() / ".config")) / "batch-studio"
CONF_FILE = CONF_DIR / "ssh.json"
FORM_FILE = CONF_DIR / "form.json"
DEFAULT_SSH = {"host": "root@31.57.17.207", "remote": "/var/lib/geocoin-parts/batches"}

# ------------------------------------------------------------------ i18n
LOCALES = ("ru", "en", "de", "es", "zh")
I18N = {
    "ru": {
        "langName": "Русский", "subtitle": "ВЫПУСК ТИРАЖА · provision → labelgen → чекер",
        "newBatch": "НОВЫЙ ТИРАЖ", "fLabel": "Метка партии", "fUnits": "Единиц в тираже",
        "fBrand": "Бренд этикетки", "brandTip": "оформление этикетки: GeoCoin — базовое, Cantabria Labs — профиль клиента",
                "fUrl": "URL проверки (QR)", "fDir": "Каталог вывода",
        "fItem": "Наименование имущества", "fIssue": "Адрес выпуска (типография)",
        "fRecipient": "Получатель: наименование", "fRecipientAddr": "Получатель: адрес",
        "itemPh": "напр. Фара передняя левая Porsche 977 (лучше латиницей)",
        "issuePh": "адрес типографии/завода, где печатаются этикетки",
        "recipientPh": "кому передаётся партия: наименование",
        "recipientAddrPh": "кому передаётся партия: адрес",
        "ready": "готово", "generating": "генерация батча…", "batchReady": "батч готов",
        "labelsReady": "этикетки готовы", "labeling": "генерация этикеток…",
        "errGen": "ошибка генерации — см. журнал", "errPrint": "ошибка печати — см. журнал",
        "btnProvision": "Сгенерировать тираж", "btnLabels": "Этикетки", "btnOpen": "Открыть папку",
        "btnDeploy": "Отправить на сервер", "btnOpenFile": "Открыть файл",
        "deploy": "ДЕПЛОЙ НА СЕРВЕР", "sHost": "Сервер (user@ip)", "sRemote": "Путь на сервере",
        "sPass": "Пароль SSH", "sRemember": "запомнить пароль (хранится локально, chmod 600)",
        "sAuto": "сразу заливать партию на сервер после генерации",
        "passPh": "пароль SSH (root)",
        "deploying": "заливка на сервер…", "deployed": "{name}: на сервере, чекер перезапущен",
        "errDeploy": "ошибка заливки — см. журнал", "needPass": "батч готов — введите пароль SSH для авто-заливки",
        "deployNow": "заливка уже идёт…", "waitOp": "дождитесь завершения текущей операции…",
        "busyLabels": "дождитесь генерации/заливки — потом этикетки",
        "busyLog": "⏳ Этикетки: процесс занят, нажатие проигнорировано",
        "autoLabels": "→ автопечать этикеток…", "okDeploy": "OK: батч на сервере и загружен чекером",
        "print": "ПЕЧАТЬ", "printLimit": "Этикеток на пробу (0 = весь батч)",
        "open": "Открыть", "pdfFmt": "labels.pdf (листы A4)",
        "log": "ЖУРНАЛ", "secretWarn": "⚠  secrets.tsv содержит инсталляционные коды тиража «{label}» — единственный экземпляр. Печатайте только из закрытого контура, скретч-зону закрывать при печати, print-manifest.csv и secrets.tsv уничтожить после печати тиража.",
        "noFileT": "Нет файла", "noFile": "Сначала сгенерируйте этикетки.",
        "themeTip": "Светлая / тёмная тема", "themeDark": "☾ тёмная", "themeLight": "☀ светлая",
    },
    "en": {
        "langName": "English", "subtitle": "BATCH ISSUANCE · provision → labelgen → checker",
        "newBatch": "NEW BATCH", "fLabel": "Batch label", "fUnits": "Units in batch",
        "fBrand": "Label brand", "brandTip": "label style: GeoCoin — default, Cantabria Labs — client profile",
                "fUrl": "Verification URL (QR)", "fDir": "Output directory",
        "fItem": "Item name", "fIssue": "Printing facility address",
        "fRecipient": "Recipient: name", "fRecipientAddr": "Recipient: address",
        "itemPh": "e.g. Front left headlight Porsche 977",
        "issuePh": "address of the print shop / plant where labels are printed",
        "recipientPh": "batch recipient: name",
        "recipientAddrPh": "batch recipient: address",
        "ready": "ready", "generating": "generating batch…", "batchReady": "batch ready",
        "labelsReady": "labels ready", "labeling": "generating labels…",
        "errGen": "generation error — see log", "errPrint": "print error — see log",
        "btnProvision": "Generate batch", "btnLabels": "Labels", "btnOpen": "Open folder",
        "btnDeploy": "Send to server", "btnOpenFile": "Open file",
        "deploy": "SERVER DEPLOY", "sHost": "Server (user@ip)", "sRemote": "Remote path",
        "sPass": "SSH password", "sRemember": "remember password (stored locally, chmod 600)",
        "sAuto": "upload batch to the server right after generation",
        "passPh": "SSH password (root)",
        "deploying": "uploading to server…", "deployed": "{name}: on server, checker restarted",
        "errDeploy": "upload error — see log", "needPass": "batch ready — enter SSH password for auto-upload",
        "deployNow": "upload already in progress…", "waitOp": "wait for the current operation to finish…",
        "busyLabels": "wait for generation/upload, then labels",
        "busyLog": "⏳ Labels: process busy, click ignored",
        "autoLabels": "→ auto-printing labels…", "okDeploy": "OK: batch on server, loaded by checker",
        "print": "PRINT", "printLimit": "Sample labels (0 = full batch)",
        "open": "Open", "pdfFmt": "labels.pdf (A4 sheets)",
        "log": "LOG", "secretWarn": "⚠  secrets.tsv contains the installation codes of batch “{label}” — the only copy. Print only from a secure environment, cover the scratch zone when printing, destroy print-manifest.csv and secrets.tsv after printing the batch.",
        "noFileT": "No file", "noFile": "Generate the labels first.",
        "themeTip": "Light / dark theme", "themeDark": "☾ dark", "themeLight": "☀ light",
    },
    "de": {
        "langName": "Deutsch", "subtitle": "CHARGEN-AUSGABE · provision → labelgen → Checker",
        "newBatch": "NEUE CHARGE", "fLabel": "Chargen-Label", "fUnits": "Einheiten in der Charge",
        "fBrand": "Etiketten-Marke", "brandTip": "Etikettenstil: GeoCoin — Standard, Cantabria Labs — Kundenprofil",
                "fUrl": "Prüf-URL (QR)", "fDir": "Ausgabeverzeichnis",
        "fItem": "Bezeichnung des Gegenstands", "fIssue": "Druckadresse (Druckerei)",
        "fRecipient": "Empfänger: Name", "fRecipientAddr": "Empfänger: Adresse",
        "itemPh": "z. B. Vorderer Scheinwerfer links Porsche 977",
        "issuePh": "Adresse der Druckerei / des Werks",
        "recipientPh": "Charge geht an: Name",
        "recipientAddrPh": "Charge geht an: Adresse",
        "ready": "bereit", "generating": "Charge wird erzeugt…", "batchReady": "Charge bereit",
        "labelsReady": "Etiketten bereit", "labeling": "Etiketten werden erzeugt…",
        "errGen": "Fehler beim Erzeugen — siehe Protokoll", "errPrint": "Druckfehler — siehe Protokoll",
        "btnProvision": "Charge erzeugen", "btnLabels": "Etiketten", "btnOpen": "Ordner öffnen",
        "btnDeploy": "An Server senden", "btnOpenFile": "Datei öffnen",
        "deploy": "DEPLOY AUF SERVER", "sHost": "Server (user@ip)", "sRemote": "Pfad auf dem Server",
        "sPass": "SSH-Passwort", "sRemember": "Passwort merken (lokal, chmod 600)",
        "sAuto": "Charge direkt nach dem Erzeugen auf den Server laden",
        "passPh": "SSH-Passwort (root)",
        "deploying": "Upload zum Server…", "deployed": "{name}: auf dem Server, Checker neu gestartet",
        "errDeploy": "Upload-Fehler — siehe Protokoll", "needPass": "Charge bereit — SSH-Passwort für Auto-Upload eingeben",
        "deployNow": "Upload läuft bereits…", "waitOp": "Warten Sie auf den Abschluss der laufenden Operation…",
        "busyLabels": "warten, dann Etiketten",
        "busyLog": "⏳ Etiketten: Prozess beschäftigt, Klick ignoriert",
        "autoLabels": "→ Etiketten automatisch erzeugen…", "okDeploy": "OK: Charge auf dem Server, vom Checker geladen",
        "print": "DRUCK", "printLimit": "Probeetiketten (0 = ganze Charge)",
        "open": "Öffnen", "pdfFmt": "labels.pdf (A4-Blätter)",
        "log": "PROTOKOLL", "secretWarn": "⚠  secrets.tsv enthält die Installationscodes der Charge „{label}“ — das einzige Exemplar. Nur aus gesicherter Umgebung drucken, Rubbelfläche beim Druck abdecken, print-manifest.csv und secrets.tsv nach dem Druck vernichten.",
        "noFileT": "Keine Datei", "noFile": "Bitte zuerst Etiketten erzeugen.",
        "themeTip": "Helles / dunkles Design", "themeDark": "☾ dunkel", "themeLight": "☀ hell",
    },
    "es": {
        "langName": "Español", "subtitle": "EMISIÓN DE LOTE · provision → labelgen → verificador",
        "newBatch": "NUEVO LOTE", "fLabel": "Etiqueta del lote", "fUnits": "Unidades en el lote",
        "fBrand": "Marca de la etiqueta", "brandTip": "estilo de etiqueta: GeoCoin — base, Cantabria Labs — perfil del cliente",
                "fUrl": "URL de verificación (QR)", "fDir": "Directorio de salida",
        "fItem": "Nombre del artículo", "fIssue": "Dirección de impresión",
        "fRecipient": "Destinatario: nombre", "fRecipientAddr": "Destinatario: dirección",
        "itemPh": "p. ej. Faro delantero izquierdo Porsche 977",
        "issuePh": "dirección de la imprenta / fábrica de etiquetas",
        "recipientPh": "destino del lote: nombre",
        "recipientAddrPh": "destino del lote: dirección",
        "ready": "listo", "generating": "generando lote…", "batchReady": "lote listo",
        "labelsReady": "etiquetas listas", "labeling": "generando etiquetas…",
        "errGen": "error de generación — ver registro", "errPrint": "error de impresión — ver registro",
        "btnProvision": "Generar lote", "btnLabels": "Etiquetas", "btnOpen": "Abrir carpeta",
        "btnDeploy": "Enviar al servidor", "btnOpenFile": "Abrir archivo",
        "deploy": "DESPLIEGUE AL SERVIDOR", "sHost": "Servidor (user@ip)", "sRemote": "Ruta remota",
        "sPass": "Contraseña SSH", "sRemember": "recordar contraseña (local, chmod 600)",
        "sAuto": "subir el lote al servidor justo tras generarlo",
        "passPh": "contraseña SSH (root)",
        "deploying": "subiendo al servidor…", "deployed": "{name}: en el servidor, verificador reiniciado",
        "errDeploy": "error de subida — ver registro", "needPass": "lote listo — introduzca la contraseña SSH para subirlo",
        "deployNow": "subida ya en curso…", "waitOp": "espere a que termine la operación actual…",
        "busyLabels": "espere generación/subida, luego etiquetas",
        "busyLog": "⏳ Etiquetas: proceso ocupado, clic ignorado",
        "autoLabels": "→ imprimiendo etiquetas automáticamente…", "okDeploy": "OK: lote en el servidor, cargado por el verificador",
        "print": "IMPRIMIR", "printLimit": "Etiquetas de muestra (0 = lote completo)",
        "open": "Abrir", "pdfFmt": "labels.pdf (hojas A4)",
        "log": "REGISTRO", "secretWarn": "⚠  secrets.tsv contiene los códigos de instalación del lote «{label}» — la única copia. Imprima solo en entorno seguro, cubra la zona de raspar al imprimir, destruya print-manifest.csv y secrets.tsv tras imprimir el lote.",
        "noFileT": "No hay archivo", "noFile": "Genere primero las etiquetas.",
        "themeTip": "Tema claro / oscuro", "themeDark": "☾ oscuro", "themeLight": "☀ claro",
    },
    "zh": {
        "langName": "中文", "subtitle": "批次发行 · provision → labelgen → 验证器",
        "newBatch": "新批次", "fLabel": "批次标签", "fUnits": "批内件数",
        "fBrand": "标签品牌", "brandTip": "标签样式：GeoCoin — 默认，Cantabria Labs — 客户定制",
                "fUrl": "验证 URL（二维码）", "fDir": "输出目录",
        "fItem": "物品名称", "fIssue": "印刷厂地址",
        "fRecipient": "接收方：名称", "fRecipientAddr": "接收方：地址",
        "itemPh": "例如 保时捷977 左前大灯",
        "issuePh": "印刷标签的印刷厂/工厂地址",
        "recipientPh": "批次交付：名称",
        "recipientAddrPh": "批次交付：地址",
        "ready": "就绪", "generating": "正在生成批次…", "batchReady": "批次已生成",
        "labelsReady": "标签已生成", "labeling": "正在生成标签…",
        "errGen": "生成出错 — 见日志", "errPrint": "打印出错 — 见日志",
        "btnProvision": "生成批次", "btnLabels": "标签", "btnOpen": "打开文件夹",
        "btnDeploy": "发送到服务器", "btnOpenFile": "打开文件",
        "deploy": "部署到服务器", "sHost": "服务器（user@ip）", "sRemote": "服务器路径",
        "sPass": "SSH 密码", "sRemember": "记住密码（本地保存，chmod 600）",
        "sAuto": "生成后立即上传批次到服务器",
        "passPh": "SSH 密码（root）",
        "deploying": "正在上传到服务器…", "deployed": "{name}：已上传，验证器已重启",
        "errDeploy": "上传出错 — 见日志", "needPass": "批次已生成 — 请输入 SSH 密码以自动上传",
        "deployNow": "上传正在进行…", "waitOp": "请等待当前操作完成…",
        "busyLabels": "请等待生成/上传完成，再生成标签",
        "busyLog": "⏳ 标签：进程忙，点击被忽略",
        "autoLabels": "→ 自动生成标签…", "okDeploy": "完成：批次已上传并由验证器加载",
        "print": "打印", "printLimit": "试印标签数（0 = 全批）",
        "open": "打开", "pdfFmt": "labels.pdf（A4 纸张）",
        "log": "日志", "secretWarn": "⚠  secrets.tsv 包含批次“{label}”的安装码 — 唯一一份。仅在受控环境打印，打印时贴上刮刮膜，打印完成后销毁 print-manifest.csv 和 secrets.tsv。",
        "noFileT": "没有文件", "noFile": "请先生成标签。",
        "themeTip": "浅色 / 深色主题", "themeDark": "☾ 深色", "themeLight": "☀ 浅色",
    },
}

_LANG = "ru"


def T(key: str) -> str:
    return I18N[_LANG].get(key, I18N["ru"].get(key, key))
FORM_FILE = CONF_DIR / "form.json"


# ---------------------------------------------------------------- стиль QSS
PALETTE_DARK = {
    "page": "#080b10", "surface": "rgba(13,18,26,0.94)",
    "surface2": "rgba(28,34,43,0.68)", "field": "rgba(8,12,18,0.88)",
    "text": "#f8ebd0", "strong": "#fff5de", "muted": "#b8c0cc",
    "gold": "#d6a84f", "gold_bright": "#f0c975",
    "gold_faint": "rgba(214,168,79,0.14)", "gold_soft": "rgba(214,168,79,0.38)",
    "border": "rgba(214,168,79,0.62)", "border_light": "rgba(255,243,205,0.7)",
    "blue": "#6680eb", "danger": "#e05252", "ok": "#4caf50",
    "warn_soft": "rgba(255,193,7,0.12)", "ok_soft": "rgba(76,175,80,0.14)",
    "danger_soft": "rgba(224,82,82,0.16)",
}
PALETTE_LIGHT = {
    "page": "#f7e8d5", "surface": "rgba(255,251,242,0.94)",
    "surface2": "rgba(240,221,194,0.68)", "field": "rgba(255,253,248,0.88)",
    "text": "#2b2f36", "strong": "#1c2026", "muted": "#5c6470",
    "gold": "#b8912f", "gold_bright": "#9a7a26",
    "gold_faint": "rgba(184,145,47,0.12)", "gold_soft": "rgba(184,145,47,0.4)",
    "border": "rgba(150,112,30,0.55)", "border_light": "rgba(120,90,25,0.7)",
    "blue": "#3757c6", "danger": "#c0392b", "ok": "#2e7d32",
    "warn_soft": "rgba(255,193,7,0.18)", "ok_soft": "rgba(76,175,80,0.16)",
    "danger_soft": "rgba(192,57,43,0.14)",
}


def qss(p: dict) -> str:
    return f"""
* {{ color: {p['text']}; font-family: "Manrope", "Segoe UI", sans-serif; font-size: 13px; }}
QMainWindow, QWidget#root {{ background: {p['page']}; }}
QLabel#brand {{ font-family: "Oswald", "Arial Narrow", sans-serif; font-size: 21px;
  font-weight: 600; letter-spacing: 2px; color: {p['strong']}; }}
QLabel#subtitle {{ color: {p['muted']}; font-size: 12px; letter-spacing: 1px; }}
QLabel#group {{ font-family: "Oswald", "Arial Narrow", sans-serif; font-size: 14px;
  font-weight: 500; letter-spacing: 1.5px; color: {p['gold']}; }}
QFrame#panel {{ background: {p['surface']}; border: 1px solid {p['border']};
  border-radius: 10px; }}
QFrame#panelInner {{ background: transparent; border: none; }}
QFrame#sep {{ background: {p['gold_faint']}; max-height: 1px; border: none; }}
QLineEdit, QSpinBox, QComboBox {{ background: {p['field']}; border: 1px solid
  {p['gold_soft']}; border-radius: 8px; padding: 7px 10px;
  selection-background-color: {p['gold_soft']}; }}
QLineEdit:focus, QSpinBox:focus {{ border: 1px solid {p['gold']}; }}
QComboBox::drop-down {{ border: none; width: 22px; }}
QComboBox::down-arrow {{ width: 0; height: 0;
  border-left: 5px solid transparent; border-right: 5px solid transparent;
  border-top: 6px solid {p['gold']}; margin-right: 8px; }}
QComboBox QAbstractItemView {{ background: {p['surface']}; color: {p['text']};
  border: 1px solid {p['border']}; border-radius: 8px; outline: none;
  selection-background-color: {p['gold_faint']}; selection-color: {p['strong']}; }}
QComboBox QAbstractItemView::item {{ min-height: 28px; padding: 3px 10px;
  color: {p['text']}; }}
QComboBox QAbstractItemView::item:selected {{ background: {p['gold_faint']};
  color: {p['strong']}; }}
QCheckBox {{ color: {p['text']}; }}
QCheckBox::indicator {{ width: 16px; height: 16px; border: 1px solid
  {p['gold_soft']}; border-radius: 4px; background: {p['field']}; }}
QCheckBox::indicator:hover {{ border-color: {p['gold']}; }}
QCheckBox::indicator:checked {{ background: {p['gold']}; border-color: {p['gold']}; }}
QSpinBox::up-button, QSpinBox::down-button {{ background: {p['field']};
  border: none; width: 18px; }}
QSpinBox::up-button:hover, QSpinBox::down-button:hover {{ background: {p['gold_faint']}; }}
QSpinBox::up-arrow {{ border-left: 4px solid transparent; border-right: 4px solid transparent;
  border-bottom: 5px solid {p['gold']}; }}
QSpinBox::down-arrow {{ border-left: 4px solid transparent; border-right: 4px solid transparent;
  border-top: 5px solid {p['gold']}; }}
QMessageBox, QDialog {{ background: {p['page']}; color: {p['text']}; }}
QMessageBox QLabel {{ color: {p['text']}; font-size: 13px; }}
QMessageBox QPushButton {{ min-width: 90px; }}
QMenu {{ background: {p['surface']}; color: {p['text']}; border: 1px solid
  {p['border']}; }}
QMenu::item {{ padding: 6px 24px; }}
QMenu::item:selected {{ background: {p['gold_faint']}; color: {p['strong']}; }}
QPushButton {{ background: {p['field']}; border: 1px solid {p['border']};
  border-radius: 8px; padding: 9px 16px; font-weight: 600; color: {p['strong']}; }}
QPushButton:hover {{ background: {p['gold_faint']}; border-color: {p['gold']}; }}
QPushButton:disabled {{ color: {p['muted']}; border-color: {p['gold_soft']}; }}
QPushButton#primary {{ background: {p['blue']}; border-color: {p['blue']};
  color: #fff; padding: 10px 20px; }}
QPushButton#primary:hover {{ background: #4b69dd; }}
QPushButton#gold {{ background: {p['gold_faint']}; color: {p['gold_bright']}; }}
QPlainTextEdit#log {{ background: {p['field']}; border: 1px solid
  {p['gold_soft']}; border-radius: 8px; font-family: "JetBrains Mono",
  "Consolas", monospace; font-size: 11.5px; }}
QLabel#secretWarn {{ background: {p['warn_soft']}; border: 1px solid
  {p['border']}; border-radius: 8px; padding: 10px 12px; }}
QLabel#okBadge {{ background: {p['ok_soft']}; color: {p['ok']};
  border-radius: 6px; padding: 3px 10px; font-weight: 700; }}
QToolButton#theme {{ background: transparent; border: 1px solid {p['border']};
  border-radius: 8px; color: {p['gold']}; font-size: 15px; padding: 4px 10px; }}
QToolButton#theme:hover {{ background: {p['gold_faint']}; }}
QScrollArea {{ background: transparent; border: none; }}
QScrollBar:vertical {{ background: transparent; width: 9px; }}
QScrollBar::handle:vertical {{ background: {p['gold_soft']}; border-radius: 4px;
  min-height: 30px; }}
QScrollBar::add-line:vertical, QScrollBar::sub-line:vertical {{ height: 0; }}
QToolTip {{ background: {p['surface2']}; color: {p['text']};
  border: 1px solid {p['border']}; }}
"""


# ------------------------------------------------------------------ helpers
def load_fonts() -> None:
    """Регистрируем фирменные woff2 нельзя, но пробуем otf/ttf рядом."""
    for f in ASSETS.glob("*.ttf"):
        QFontDatabase.addApplicationFont(str(f))


def set_theme(widget: QWidget, dark: bool) -> None:
    QApplication.instance().setStyleSheet(qss(PALETTE_DARK if dark else PALETTE_LIGHT))
    widget.window().setProperty("dark", dark)


def is_dark(widget: QWidget) -> bool:
    return widget.window().property("dark") is not False


# ------------------------------------------------------------------- панели
class Panel(QFrame):
    def __init__(self, title: str):
        super().__init__()
        self.setObjectName("panel")
        lay = QVBoxLayout(self)
        lay.setContentsMargins(16, 14, 16, 16)
        lay.setSpacing(10)
        self.title = QLabel(title)
        self.title.setObjectName("group")
        lay.addWidget(self.title)


class BatchStudio(QWidget):
    def __init__(self):
        super().__init__()
        self.setObjectName("root")
        self.dark = True
        self.proc: QProcess | None = None
        self.deploy_proc: QProcess | None = None
        self.out_dir = DEFAULT_OUT

        header = self.build_header()
        self.form_panel = self.build_form()
        self.print_panel = self.build_print()
        self.log_panel = self.build_log()

        page = QVBoxLayout(self)
        page.setContentsMargins(0, 0, 0, 0)
        page.setSpacing(0)
        page.addWidget(header)
        scroll_area = QScrollArea()
        scroll_area.setWidgetResizable(True)
        body = QWidget()
        body_lay = QVBoxLayout(body)
        body_lay.setContentsMargins(28, 22, 28, 28)
        body_lay.setSpacing(16)
        body_lay.addWidget(self.form_panel)
        body_lay.addWidget(self.print_panel)
        body_lay.addWidget(self.log_panel)
        scroll_area.setWidget(body)
        page.addWidget(scroll_area, 1)
        self.resize(920, 760)
        self.setWindowTitle("GeoCoin Parts · Выпуск тиража")
        set_theme(self, True)

    # -- шапка
    def build_header(self) -> QFrame:
        frame = QFrame()
        frame.setObjectName("panel")
        frame.setStyleSheet(f"QFrame#panel {{ border-top: none; border-left: none; border-right: none; border-radius: 0; }}")
        lay = QHBoxLayout(frame)
        lay.setContentsMargins(28, 14, 28, 14)
        logo = QLabel()
        mark = ASSETS / "geocoin-mark.png"
        if mark.exists():
            pix = QPixmap(str(mark)).scaled(34, 34, Qt.KeepAspectRatio, Qt.SmoothTransformation)
            logo.setPixmap(pix)
        brand = QLabel("GEOCOIN PARTS")
        brand.setObjectName("brand")
        self.sub = QLabel(T("subtitle"))
        self.sub.setObjectName("subtitle")
        col = QVBoxLayout()
        col.setSpacing(0)
        col.addWidget(brand)
        col.addWidget(self.sub)
        lay.addWidget(logo)
        lay.addSpacing(10)
        lay.addLayout(col)
        lay.addStretch()
        self.lang_combo = QComboBox()
        for code in LOCALES:
            self.lang_combo.addItem(I18N[code]["langName"], code)
        self.lang_combo.setCurrentIndex(list(LOCALES).index(_LANG))
        self.lang_combo.setFixedWidth(140)
        self.lang_combo.setToolTip("Language / Язык")
        self.lang_combo.currentIndexChanged.connect(self.change_locale)
        lay.addWidget(self.lang_combo)
        lay.addSpacing(8)
        self.theme_btn = QToolButton()
        self.theme_btn.setObjectName("theme")
        self.theme_btn.setText(T("themeDark"))
        self.theme_btn.setToolTip(T("themeTip"))
        self.theme_btn.clicked.connect(self.toggle_theme)
        lay.addWidget(self.theme_btn)
        return frame

    def change_locale(self, idx: int) -> None:
        global _LANG
        _LANG = self.lang_combo.itemData(idx) or "ru"
        try:
            FORM_FILE.parent.mkdir(parents=True, exist_ok=True)
            cfg = {}
            try:
                cfg = json.loads(FORM_FILE.read_text())
            except Exception:
                pass
            cfg["locale"] = _LANG
            FORM_FILE.write_text(json.dumps(cfg, ensure_ascii=False, indent=1))
            FORM_FILE.chmod(0o600)
        except Exception:
            pass
        self.apply_locale()
        self.status.setText(T("ready"))

    def apply_locale(self) -> None:
        self.sub.setText(T("subtitle"))
        self.theme_btn.setText(T("themeDark") if self.dark else T("themeLight"))
        self.theme_btn.setToolTip(T("themeTip"))
        # панель «Новый тираж»
        self.pan_new.title.setText(T("newBatch"))
        self.lbl_label.setText(T("fLabel"))
        self.lbl_units.setText(T("fUnits"))
        self.lbl_url.setText(T("fUrl"))
        self.lbl_dir.setText(T("fDir"))
        self.lbl_item.setText(T("fItem"))
        self.lbl_issue.setText(T("fIssue"))
        self.lbl_recipient.setText(T("fRecipient"))
        self.lbl_recipient_addr.setText(T("fRecipientAddr"))
        self.f_item.setPlaceholderText(T("itemPh"))
        self.f_issue.setPlaceholderText(T("issuePh"))
        self.f_recipient.setPlaceholderText(T("recipientPh"))
        self.f_recipient_addr.setPlaceholderText(T("recipientAddrPh"))
        self.f_item.setToolTip(T("fItem"))
        self.f_issue.setToolTip(T("fIssue"))
        self.btn_provision.setText(T("btnProvision"))
        self.btn_labels.setText(T("btnLabels"))
        self.btn_open.setText(T("btnOpen"))
        # деплой
        self.pan_deploy.title.setText(T("deploy"))
        self.lbl_host.setText(T("sHost"))
        self.lbl_remote.setText(T("sRemote"))
        self.lbl_pass.setText(T("sPass"))
        self.s_remember.setText(T("sRemember"))
        self.s_auto.setText(T("sAuto"))
        self.s_pass.setPlaceholderText(T("passPh"))
        self.btn_deploy.setText(T("btnDeploy"))
        # печать и журнал
        self.pan_print.title.setText(T("print"))
        self.lbl_limit.setText(T("printLimit"))
        self.lbl_open.setText(T("open"))
        self.f_sheet.setItemText(0, T("pdfFmt"))
        self.lbl_brand.setText(T("fBrand"))
        self.lbl_brand.setToolTip(T("brandTip"))
        self.f_brand.setToolTip(T("brandTip"))
        self.btn_open_file.setText(T("btnOpenFile"))
        self.pan_log.title.setText(T("log"))
        if not self.secret_warn.isHidden():
            self.show_secret_warning()

    def toggle_theme(self) -> None:
        self.dark = not self.dark
        set_theme(self, self.dark)
        self.theme_btn.setText(T("themeDark") if self.dark else T("themeLight"))

    # -- форма выпуска
    def build_form(self) -> Panel:
        self.pan_new = Panel(T("newBatch"))
        grid = QGridLayout()
        grid.setHorizontalSpacing(12)
        grid.setVerticalSpacing(10)
        self.f_label = QLineEdit("batch-0002")
        self.f_label.setToolTip("Метка партии: артикул / завод, напр. PORSCHE-977-PILOT")
        self.f_units = QSpinBox()
        self.f_units.setRange(1, 2_000_000)
        self.f_units.setValue(1000)
        self.f_units.setGroupSeparatorShown(True)
        self.f_item = QLineEdit()
        self.f_item.setPlaceholderText("напр. Фара передняя левая Porsche 977 (лучше латиницей)")
        self.f_item.setToolTip("Наименование имущества — попадает в batch.json, на каждую этикетку и в print-manifest.csv")
        self.f_issue = QLineEdit()
        self.f_issue.setPlaceholderText("адрес типографии/завода, где печатаются этикетки")
        self.f_issue.setToolTip("Адрес выпуска — шапка листов PDF, batch.json, print-manifest.csv")
        self.f_recipient = QLineEdit()
        self.f_recipient.setPlaceholderText("кому передаётся партия: наименование")
        self.f_recipient_addr = QLineEdit()
        self.f_recipient_addr.setPlaceholderText("кому передаётся партия: адрес")
        self.f_url = QLineEdit(DEFAULT_URL)
        self.f_url.setToolTip("Шаблон URL для открытого QR; {unit} = unit_id")
        self.f_dir = QLineEdit(str(DEFAULT_OUT))
        pick = QPushButton("…")
        pick.setFixedWidth(36)
        pick.clicked.connect(self.pick_dir)

        self.lbl_label = QLabel(T("fLabel"))
        grid.addWidget(self.lbl_label, 0, 0)
        grid.addWidget(self.f_label, 0, 1)
        self.lbl_units = QLabel(T("fUnits"))
        grid.addWidget(self.lbl_units, 1, 0)
        grid.addWidget(self.f_units, 1, 1)
        self.lbl_url = QLabel(T("fUrl"))
        grid.addWidget(self.lbl_url, 2, 0)
        grid.addWidget(self.f_url, 2, 1)
        self.lbl_item = QLabel(T("fItem"))
        grid.addWidget(self.lbl_item, 4, 0)
        grid.addWidget(self.f_item, 4, 1)
        self.lbl_issue = QLabel(T("fIssue"))
        grid.addWidget(self.lbl_issue, 5, 0)
        grid.addWidget(self.f_issue, 5, 1)
        self.lbl_recipient = QLabel(T("fRecipient"))
        grid.addWidget(self.lbl_recipient, 6, 0)
        grid.addWidget(self.f_recipient, 6, 1)
        self.lbl_recipient_addr = QLabel(T("fRecipientAddr"))
        grid.addWidget(self.lbl_recipient_addr, 7, 0)
        grid.addWidget(self.f_recipient_addr, 7, 1)
        self.lbl_dir = QLabel(T("fDir"))
        grid.addWidget(self.lbl_dir, 3, 0)
        row = QHBoxLayout()
        row.addWidget(self.f_dir, 1)
        row.addWidget(pick)
        grid.addLayout(row, 3, 1)
        grid.setColumnStretch(1, 1)
        p = self.pan_new
        p.layout().addLayout(grid)
        p.layout().addWidget(self.build_deploy())

        bar = QHBoxLayout()
        self.btn_provision = QPushButton(T("btnProvision"))
        self.btn_provision.setObjectName("primary")
        self.btn_provision.clicked.connect(self.run_provision)
        self.btn_labels = QPushButton(T("btnLabels"))
        self.btn_labels.setObjectName("gold")
        self.btn_labels.setEnabled(False)
        self.btn_labels.clicked.connect(self.run_labelgen)
        self.btn_open = QPushButton(T("btnOpen"))
        self.btn_open.setEnabled(False)
        self.btn_open.clicked.connect(self.open_out_dir)
        self.status = QLabel(T("ready"))
        self.status.setObjectName("subtitle")
        bar.addWidget(self.status)
        bar.addStretch()
        bar.addWidget(self.btn_open)
        bar.addWidget(self.btn_labels)
        bar.addWidget(self.btn_provision)
        p.layout().addLayout(bar)

        self.secret_warn = QLabel("")
        self.secret_warn.setObjectName("secretWarn")
        self.secret_warn.setWordWrap(True)
        self.secret_warn.hide()
        p.layout().addWidget(self.secret_warn)
        return p

    # -- деплой на сервер
    def build_deploy(self) -> QFrame:
        fr = QFrame()
        fr.setObjectName("panelInner")
        self.pan_deploy = Panel(T("deploy"))
        inner = QVBoxLayout()
        inner.setContentsMargins(0, 4, 0, 0)
        inner.addWidget(fr)
        self.pan_deploy.layout().addLayout(inner)
        grid = QGridLayout(fr)
        grid.setContentsMargins(0, 4, 0, 0)
        grid.setHorizontalSpacing(12)
        grid.setVerticalSpacing(8)
        cfg = self.load_ssh_conf()
        self.s_host = QLineEdit(cfg.get("host", DEFAULT_SSH["host"]))
        self.s_host.setToolTip("user@ip")
        self.s_remote = QLineEdit(cfg.get("remote", DEFAULT_SSH["remote"]))
        self.s_pass = QLineEdit()
        self.s_pass.setEchoMode(QLineEdit.Password)
        self.s_pass.setPlaceholderText(T("passPh"))
        self.s_remember = QCheckBox(T("sRemember"))
        self.s_remember.setChecked(cfg.get("remember", False))
        self.s_auto = QCheckBox(T("sAuto"))
        self.s_auto.setChecked(True)
        self.btn_deploy = QPushButton(T("btnDeploy"))
        self.btn_deploy.setObjectName("gold")
        self.btn_deploy.setEnabled(False)
        self.btn_deploy.clicked.connect(self.run_deploy)
        self.lbl_host = QLabel(T("sHost"))
        grid.addWidget(self.lbl_host, 0, 0)
        grid.addWidget(self.s_host, 0, 1, 1, 2)
        self.lbl_remote = QLabel(T("sRemote"))
        grid.addWidget(self.lbl_remote, 1, 0)
        grid.addWidget(self.s_remote, 1, 1, 1, 2)
        self.lbl_pass = QLabel(T("sPass"))
        grid.addWidget(self.lbl_pass, 2, 0)
        grid.addWidget(self.s_pass, 2, 1, 1, 2)
        grid.addWidget(self.s_remember, 3, 0, 1, 2)
        grid.addWidget(self.s_auto, 4, 0, 1, 2)
        grid.addWidget(self.btn_deploy, 3, 2, 2, 1)
        grid.setColumnStretch(1, 1)
        self.load_saved_password()
        return self.pan_deploy

    def load_form(self) -> None:
        try:
            data = json.loads(FORM_FILE.read_text())
            for key, attr in (("item", "f_item"), ("issue", "f_issue"),
                              ("recipient", "f_recipient"), ("recipient_addr", "f_recipient_addr")):
                if key in data:
                    getattr(self, attr).setText(data[key])
            if data.get("brand"):
                idx = self.f_brand.findData(data["brand"])
                if idx >= 0:
                    self.f_brand.setCurrentIndex(idx)
        except Exception:
            pass

    def save_form(self) -> None:
        try:
            data = {}
            try:
                data = json.loads(FORM_FILE.read_text())
            except Exception:
                pass
            data.update({
                "item": self.f_item.text(), "issue": self.f_issue.text(),
                "recipient": self.f_recipient.text(), "recipient_addr": self.f_recipient_addr.text(),
                "brand": self.f_brand.currentData(),
            })
            FORM_FILE.parent.mkdir(parents=True, exist_ok=True)
            FORM_FILE.write_text(json.dumps(data, ensure_ascii=False, indent=1))
            FORM_FILE.chmod(0o600)
        except Exception:
            pass

    @staticmethod
    def load_ssh_conf() -> dict:
        try:
            return json.loads(CONF_FILE.read_text())
        except Exception:
            return {}

    def save_ssh_conf(self) -> None:
        CONF_DIR.mkdir(parents=True, exist_ok=True)
        data = {"host": self.s_host.text().strip(), "remote": self.s_remote.text().strip(),
                "remember": self.s_remember.isChecked()}
        if data["remember"]:
            data["password"] = self.s_pass.text()
        CONF_FILE.write_text(json.dumps(data, indent=1))
        CONF_FILE.chmod(0o600)

    def load_saved_password(self) -> None:
        cfg = self.load_ssh_conf()
        if cfg.get("remember") and cfg.get("password"):
            self.s_pass.setText(cfg["password"])

    def deploy_cmd(self) -> str:
        """Одна bash-цепочка: scp партии на сервер и перезапуск чекера."""
        host = self.s_host.text().strip()
        remote = self.s_remote.text().strip().rstrip("/")
        name = self.batch_dir.name
        src = self.batch_dir / "server-upload"
        # IdentitiesOnly + только пароль: без этого ssh предлагает ключи агента и
        # сервер обрывает связь ("Too many authentication failures") до пароля.
        # Пути через shlex.quote: имена с пробелами ("Рабочий стол", "Колотушкин
        # Договор") не должны рваться по пробелам.
        q = shlex.quote
        opts = "-o StrictHostKeyChecking=no -o IdentitiesOnly=yes -o PubkeyAuthentication=no"
        mkdir_cmd = q(f"mkdir -p {remote}/{name}")
        restart_cmd = q("systemctl restart geocoin-parts && sleep 4 && journalctl -u geocoin-parts -n 4 --no-pager | tail -3")
        return (
            f"set -e; ssh {opts} {q(host)} {mkdir_cmd}; "
            f"scp {opts} {q(str(src / 'batch.json'))} {q(str(src / 'units.csv'))} {q(host + ':' + remote + '/' + name + '/')}; "
            f"ssh {opts} {q(host)} {restart_cmd}"
        )

    def run_deploy(self) -> None:
        if self.deploy_proc or not getattr(self, "batch_dir", None):
            if self.deploy_proc:
                self.status.setText(T("deployNow"))
            return
        if not (self.batch_dir / "server-upload").exists():
            self.stage_deploy()
        if self.s_remember.isChecked() or self.s_pass.text():
            self.save_ssh_conf()
        ask = tempfile.NamedTemporaryFile(mode="w", suffix=".sh", delete=False)
        ask.write(f"#!/bin/sh\necho '{self.s_pass.text()}'\n")
        ask.close()
        os.chmod(ask.name, 0o700)
        env = dict(os.environ, SSH_ASKPASS=ask.name, SSH_ASKPASS_REQUIRE="force", DISPLAY=os.environ.get("DISPLAY", ":0"))
        self._askpass = ask.name  # держим ссылку, файл чистим по завершении
        self.status.setText(T("deploying"))
        self.btn_deploy.setEnabled(False)
        self.log_append(f"$ {self.deploy_cmd().split('; ', 1)[1]}")
        self.deploy_proc = QProcess(self)
        self.deploy_proc.setProcessEnvironment(self._qenv(env))
        self.deploy_proc.readyReadStandardOutput.connect(lambda: self.log_append(
            self.deploy_proc.readAllStandardOutput().data().decode(errors="replace")))
        self.deploy_proc.readyReadStandardError.connect(lambda: self.log_append(
            self.deploy_proc.readAllStandardError().data().decode(errors="replace")))
        self.deploy_proc.finished.connect(self.deploy_done)
        self.deploy_proc.start("/bin/bash", ["-c", self.deploy_cmd()])

    @staticmethod
    def _qenv(env: dict):
        from PySide6.QtCore import QProcessEnvironment
        pe = QProcessEnvironment.systemEnvironment()
        for k, v in env.items():
            pe.insert(k, v)
        return pe

    def deploy_done(self, code: int, _st) -> None:
        self.deploy_proc = None
        self.btn_deploy.setEnabled(True)
        try:
            os.unlink(self._askpass)
        except Exception:
            pass
        if code == 0:
            self.status.setText(T("deployed").format(name=self.batch_dir.name))
            self.log_append(T("okDeploy"))
            if not (self.batch_dir / "labels" / "labels.pdf").exists():
                self.log_append(T("autoLabels"))
                self.run_labelgen()
        else:
            self.status.setText(T("errDeploy"))

    def pick_dir(self) -> None:
        d = QFileDialog.getExistingDirectory(self, "Каталог вывода", self.f_dir.text())
        if d:
            self.f_dir.setText(d)

    # -- печать
    def build_print(self) -> Panel:
        self.pan_print = p = Panel(T("print"))
        lay = p.layout()
        grid = QGridLayout()
        grid.setHorizontalSpacing(12)
        self.f_limit = QSpinBox()
        self.f_limit.setRange(0, 2_000_000)
        self.f_limit.setValue(24)
        self.f_sheet = QComboBox()
        self.f_sheet.addItems([T("pdfFmt"), "preview.html"])
        self.f_brand = QComboBox()
        self.f_brand.addItem("GeoCoin", "geocoin")
        self.f_brand.addItem("Cantabria Labs", "cantabria")
        self.f_brand.setFixedWidth(160)
        self.lbl_brand = QLabel(T("fBrand"))
        self.lbl_limit = QLabel(T("printLimit"))
        grid.addWidget(self.lbl_limit, 0, 0)
        grid.addWidget(self.f_limit, 0, 1)
        self.f_limit.setFixedWidth(160)
        self.lbl_open = QLabel(T("open"))
        grid.addWidget(self.lbl_open, 1, 0)
        grid.addWidget(self.f_sheet, 1, 1)
        grid.addWidget(self.lbl_brand, 2, 0)
        grid.addWidget(self.f_brand, 2, 1)
        grid.setColumnStretch(1, 1)
        lay.addLayout(grid)
        bar = QHBoxLayout()
        self.btn_open_file = QPushButton(T("btnOpenFile"))
        self.btn_open_file.clicked.connect(self.open_print)
        bar.addWidget(self.btn_open_file)
        bar.addStretch()
        self.print_status = QLabel("")
        self.print_status.setObjectName("subtitle")
        bar.addWidget(self.print_status)
        lay.addLayout(bar)
        return p

    # -- журнал
    def build_log(self) -> Panel:
        self.pan_log = p = Panel(T("log"))
        self.log = QPlainTextEdit()
        self.log.setObjectName("log")
        self.log.setReadOnly(True)
        self.log.setMaximumHeight(200)
        p.layout().addWidget(self.log)
        return p

    # ------------------------------------------------------------- процессы
    def log_append(self, text: str) -> None:
        self.log.appendPlainText(text.rstrip())

    def run_provision(self) -> None:
        if self.proc:
            self.status.setText(T("waitOp"))
            return
        out = Path(self.f_dir.text()) / self.f_label.text().strip()
        out.parent.mkdir(parents=True, exist_ok=True)
        self.status.setText(T("generating"))
        self.btn_provision.setEnabled(False)
        self.proc = QProcess(self)
        self.proc.setWorkingDirectory(str(ROOT))
        self.proc.readyReadStandardOutput.connect(lambda: self.log_append(
            self.proc.readAllStandardOutput().data().decode(errors="replace")))
        self.proc.readyReadStandardError.connect(lambda: self.log_append(
            self.proc.readAllStandardError().data().decode(errors="replace")))
        self.proc.finished.connect(self.provision_done)
        self.log_append(f"$ provision -n {self.f_units.value()} -label {self.f_label.text().strip()} -out {out}")
        self.log_append(f"$ provision -n {self.f_units.value()} -label {self.f_label.text().strip()} -out {out}")
        args = ["-n", str(self.f_units.value()),
                "-label", self.f_label.text().strip(),
                "-out", str(out),
                "-item", self.f_item.text().strip(),
                "-issue-address", self.f_issue.text().strip(),
                "-recipient", self.f_recipient.text().strip(),
                "-recipient-address", self.f_recipient_addr.text().strip()]
        self.proc.start(str(BIN / "provision"), args)
        self.save_form()
        self.batch_dir = out

    def provision_done(self, code: int, _st) -> None:
        self.proc = None
        self.btn_provision.setEnabled(True)
        if code != 0:
            self.status.setText(T("errGen"))
            return
        self.log_append("OK: units.csv / batch.json / secrets.tsv созданы")
        self.stage_deploy()
        self.btn_labels.setEnabled(True)
        self.btn_deploy.setEnabled(True)
        self.status.setText(T("batchReady"))
        self.show_secret_warning()
        self.btn_open.setEnabled(True)
        if self.s_auto.isChecked() and self.s_pass.text():
            self.run_deploy()
        elif self.s_auto.isChecked():
            self.status.setText(T("needPass"))

    def stage_deploy(self) -> None:
        """Копия для сервера: batch.json + units.csv БЕЗ secrets.tsv."""
        deploy = self.batch_dir / "server-upload"
        deploy.mkdir(exist_ok=True)
        for name in ("batch.json", "units.csv"):
            shutil.copy2(self.batch_dir / name, deploy / name)
        self.log_append(f"→ копия для чекера (без secrets): {deploy}")

    def show_secret_warning(self) -> None:
        self.secret_warn.setText(T("secretWarn").format(label=self.f_label.text()))
        self.secret_warn.show()

    def run_labelgen(self) -> None:
        if self.proc:
            self.status.setText("дождитесь завершения генерации/заливки — потом этикетки")
            self.log_append(T("busyLog"))
            return
        self.status.setText(T("labeling"))
        self.btn_labels.setEnabled(False)
        self.proc = QProcess(self)
        self.proc.setWorkingDirectory(str(ROOT))
        self.proc.readyReadStandardOutput.connect(lambda: self.log_append(
            self.proc.readAllStandardOutput().data().decode(errors="replace")))
        self.proc.readyReadStandardError.connect(lambda: self.log_append(
            self.proc.readAllStandardError().data().decode(errors="replace")))
        self.proc.finished.connect(self.labelgen_done)
        self.log_append(f"$ labelgen -batch {self.batch_dir} -limit {self.f_limit.value()}"
                        f" -public-url {self.f_url.text()} -brand {self.f_brand.currentData()}")
        self.proc.start(str(BIN / "labelgen"),
                        ["-batch", str(self.batch_dir),
                         "-out", str(self.batch_dir / "labels"),
                         "-limit", str(self.f_limit.value()),
                         "-public-url", self.f_url.text(),
                         "-brand", self.f_brand.currentData() or "geocoin"])
        self.labels_dir = self.batch_dir / "labels"

    def labelgen_done(self, code: int, _st) -> None:
        self.proc = None
        self.btn_labels.setEnabled(True)
        if code != 0:
            self.status.setText(T("errPrint"))
            return
        self.log_append(f"OK: {self.labels_dir}")
        self.status.setText(T("labelsReady"))
        self.print_status.setText(str(self.labels_dir))

    # -- открытия
    def open_out_dir(self) -> None:
        subprocess.Popen(["xdg-open", str(self.batch_dir)],
                         stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    def open_print(self) -> None:
        target = self.labels_dir / ("labels.pdf" if self.f_sheet.currentIndex() == 0 else "preview.html")
        if target.exists():
            if self.f_sheet.currentIndex() == 0:
                subprocess.Popen(["xdg-open", str(target)],
                                 stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            else:
                webbrowser.open(str(target))
        else:
            QMessageBox.information(self, T("noFileT"), T("noFile"))


def main() -> None:
    global _LANG
    QApplication.setHighDpiScaleFactorRoundingPolicy(Qt.HighDpiScaleFactorRoundingPolicy.PassThrough)
    app = QApplication(sys.argv)
    load_fonts()
    try:
        saved = json.loads(FORM_FILE.read_text()).get("locale")
        if saved in LOCALES:
            _LANG = saved
    except Exception:
        pass
    win = BatchStudio()
    win.load_form()
    win.show()
    sys.exit(app.exec())


if __name__ == "__main__":
    main()
