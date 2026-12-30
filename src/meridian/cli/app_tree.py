"""CLI app tree objects shared by the main router."""

from cyclopts import App

from meridian import __version__
from meridian.cli.agent_help import ALIGNED_PLAIN_FORMATTER
from meridian.cli.command_groups import GROUPS, register_group_app


def _group_help(name: str) -> str:
    group = GROUPS[name]
    return group.long_help or group.summary


def _group_app(name: str) -> App:
    return App(
        name=name,
        help=_group_help(name),
        help_epilogue="",
        help_formatter=ALIGNED_PLAIN_FORMATTER,
        help_format="plaintext",
    )


app = App(
    name="meridian",
    help="Multi-agent orchestration across Claude, Codex, and OpenCode.",
    version=f"meridian {__version__}",
    version_flags=["--version", "-v"],
    help_formatter=ALIGNED_PLAIN_FORMATTER,
    help_format="plaintext",
)
spawn_app = _group_app("spawn")
report_app = App(
    name="report",
    help="Report management commands.",
    help_epilogue="",
    help_formatter=ALIGNED_PLAIN_FORMATTER,
    help_format="plaintext",
)
session_app = _group_app("session")
session_index_app = App(
    name="index",
    help="Inspect or rebuild the disposable history index; bare `index` is `index status`.",
    help_epilogue="",
    help_formatter=ALIGNED_PLAIN_FORMATTER,
    help_format="plaintext",
)
work_app = _group_app("work")
hooks_app = _group_app("hooks")
task_dir_app = _group_app("task-dir")
models_app = _group_app("models")
streaming_app = _group_app("streaming")
test_app = _group_app("test")
config_app = _group_app("config")
statusline_app = _group_app("statusline")
workspace_app = _group_app("workspace")
kg_app = _group_app("kg")
mermaid_app = _group_app("mermaid")
artifact_app = _group_app("artifact")
notify_app = _group_app("notify")
message_app = _group_app("message")
inbox_app = _group_app("inbox")
machine_app = _group_app("machine")
idle_app = App(
    name="idle",
    help=_group_help("idle"),
    help_epilogue="",
    help_formatter=ALIGNED_PLAIN_FORMATTER,
    help_format="plaintext",
    show=False,
)
idle_keepwarm_app = App(
    name="keepwarm",
    help="Manage per-session idle keepwarm state.",
    help_epilogue="",
    help_formatter=ALIGNED_PLAIN_FORMATTER,
    help_format="plaintext",
)
qi_app = _group_app("qi")
telemetry_app = _group_app("telemetry")
completion_app = _group_app("completion")
ext_app = _group_app("ext")
context_app = _group_app("context")
scratch_app = _group_app("scratch")
standing_app = _group_app("standing")
live_app = _group_app("live")
dashboard_app = _group_app("dashboard")

app.command(spawn_app, name="spawn")
spawn_app.command(report_app, name="report")
app.command(session_app, name="session")
session_app.command(session_index_app, name="index")
app.command(work_app, name="work")
app.command(hooks_app, name="hooks")
app.command(task_dir_app, name="task-dir")
app.command(models_app, name="models")
app.command(streaming_app, name="streaming")
app.command(test_app, name="test")
app.command(config_app, name="config")
app.command(statusline_app, name="statusline")
app.command(workspace_app, name="workspace")
app.command(kg_app, name="kg")
app.command(mermaid_app, name="mermaid")
app.command(artifact_app, name="artifact")
app.command(notify_app, name="notify")
app.command(message_app, name="message")
app.command(inbox_app, name="inbox")
app.command(machine_app, name="machine")
app.command(idle_app, name="idle")
idle_app.command(idle_keepwarm_app, name="keepwarm")
app.command(qi_app, name="qi")
app.command(telemetry_app, name="telemetry")
app.command(completion_app, name="completion")
app.command(context_app, name="context")
app.command(scratch_app, name="scratch")
app.command(standing_app, name="standing")
app.command(live_app, name="live")
app.command(dashboard_app, name="dashboard")

for _group_name, _group_app_obj in {
    "spawn": spawn_app,
    "session": session_app,
    "work": work_app,
    "config": config_app,
    "statusline": statusline_app,
    "context": context_app,
    "scratch": scratch_app,
    "standing": standing_app,
    "live": live_app,
    "dashboard": dashboard_app,
    "hooks": hooks_app,
    "task-dir": task_dir_app,
    "models": models_app,
    "streaming": streaming_app,
    "test": test_app,
    "workspace": workspace_app,
    "kg": kg_app,
    "mermaid": mermaid_app,
    "artifact": artifact_app,
    "notify": notify_app,
    "message": message_app,
    "inbox": inbox_app,
    "machine": machine_app,
    "idle": idle_app,
    "qi": qi_app,
    "telemetry": telemetry_app,
    "completion": completion_app,
    "ext": ext_app,
}.items():
    register_group_app(_group_name, _group_app_obj)

__all__ = [
    "app",
    "artifact_app",
    "completion_app",
    "config_app",
    "context_app",
    "dashboard_app",
    "ext_app",
    "hooks_app",
    "idle_app",
    "idle_keepwarm_app",
    "inbox_app",
    "kg_app",
    "live_app",
    "machine_app",
    "mermaid_app",
    "message_app",
    "models_app",
    "notify_app",
    "qi_app",
    "report_app",
    "scratch_app",
    "session_app",
    "session_index_app",
    "spawn_app",
    "standing_app",
    "statusline_app",
    "streaming_app",
    "task_dir_app",
    "telemetry_app",
    "test_app",
    "work_app",
    "workspace_app",
]
