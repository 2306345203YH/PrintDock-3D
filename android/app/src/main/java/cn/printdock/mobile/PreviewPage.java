package cn.printdock.mobile;

import static cn.printdock.mobile.Data.*;
import static cn.printdock.mobile.Screen.*;

import android.app.AlertDialog;
import android.text.InputType;
import android.view.*;
import android.widget.*;

import org.json.*;

import java.util.*;

final class PreviewPage extends Page {
    private final String endpoint, name;
    private final boolean live;
    private boolean follow;
    private Toolpath path;
    private JSONObject status;
    private TraceView canvas;
    private TextView heading, caption, followButton, detail;
    private CheckBox ghost;
    private SeekBar slider;
    private Screen.Work<Toolpath> chosen;

    PreviewPage(MainActivity a, int tab, String endpoint, String label, JSONObject device) {
        super(a, device == null ? "切片预览" : "实时 3D 进度", tab, false);
        this.endpoint = endpoint;
        name = label;
        live = device != null;
        if (live) tool(R.drawable.ic_folder_open, "手动关联刀路", this::manual);
        tool(R.drawable.ic_refresh_cw, "重新读取", this::load);
    }

    @Override
    void activated() {
        if (chosen != null) {
            process(chosen);
            chosen = null;
        } else if (path == null) load();
        else {
            canvas.onResume();
            if (live) poll();
        }
    }

    @Override
    void paused() {
        if (canvas != null) canvas.onPause();
    }

    @Override
    void dispose() {
        path = null;
        canvas = null;
    }

    private void manual() {
        choose(
                "仅关联预览，不会打印",
                Arrays.asList("电脑文件库", "手机上的 G-code 或 3MF"),
                i -> {
                    if (i == 0)
                        a.task(
                                "读取文件库",
                                api::library,
                                lib -> {
                                    List<JSONObject> files = list(lib, "files");
                                    ArrayList<String> labels = new ArrayList<>();
                                    for (JSONObject f : files) labels.add(req(f, "name"));
                                    choose(
                                            "选择对应的已切片工程",
                                            labels,
                                            n ->
                                                    plate(
                                                            q ->
                                                                    process(
                                                                            () ->
                                                                                    api.trace(
                                                                                            endpoint
                                                                                                    + "/library/"
                                                                                                    + android
                                                                                                            .net
                                                                                                            .Uri
                                                                                                            .encode(
                                                                                                                    req(
                                                                                                                            files
                                                                                                                                    .get(
                                                                                                                                            n),
                                                                                                                            "id"))
                                                                                                    + q,
                                                                                            true,
                                                                                            null))));
                                });
                    else
                        plate(
                                q ->
                                        a.pickTrace(
                                                uri -> {
                                                    chosen =
                                                            () -> {
                                                                Files.Model m =
                                                                        Files.fromUri(a, uri, true);
                                                                try {
                                                                    return api.trace(
                                                                            endpoint + q, true, m);
                                                                } finally {
                                                                    m.file.delete();
                                                                }
                                                            };
                                                    if (active()) activated();
                                                }));
                });
    }

    private void plate(java.util.function.Consumer<String> accept) {
        LinearLayout box = a.column();
        pad(box, 20, 12);
        EditText n = a.field("多盘文件请填对应盘号", InputType.TYPE_CLASS_NUMBER);
        box.addView(n);
        new AlertDialog.Builder(a)
                .setTitle("指定打印盘")
                .setView(box)
                .setNegativeButton("取消", null)
                .setPositiveButton(
                        "确定",
                        (d, i) -> {
                            if (!value(n).isEmpty() && !value(n).matches("[1-9][0-9]{0,3}")) {
                                a.notifyUser("请输入正确的盘号");
                                return;
                            }
                            accept.accept(value(n).isEmpty() ? "" : "?plate=" + value(n));
                        })
                .show();
    }

    private void load() {
        process(() -> api.trace(endpoint, false, null));
    }

    private void release() {
        if (canvas != null) canvas.onPause();
        canvas = null;
        path = null;
        status = null;
        clear();
    }

    private void process(Screen.Work<Toolpath> work) {
        release();
        loading("正在读取并解析 G-code");
        fetch(
                work,
                trace -> {
                    path = trace;
                    status = trace.meta;
                    follow = live;
                    display();
                    if (live) delayed(this::poll, 2500);
                },
                this::unavailable);
    }

    private void unavailable(String message) {
        release();
        notice(message);
        action(body, "重新读取", true, this::load);
        if (live) action(body, "关联其他切片", false, this::manual);
    }

    private void poll() {
        if (path == null) return;
        fetch(
                () -> api.get(endpoint + "/status"),
                update -> {
                    String next = optional(update, "key");
                    if (next != null && !next.equals(optional(path.meta, "key"))) {
                        unavailable("打印任务已切换，已停止跟随。");
                        return;
                    }
                    status = update;
                    sync();
                    delayed(this::poll, 2500);
                },
                err -> {
                    status = null;
                    sync();
                    delayed(this::poll, 5000);
                });
    }

    private void display() {
        clear();
        LinearLayout card = card();
        label(card, name);
        heading = text("", 16, BLUE, true);
        a.space(card, 8);
        card.addView(heading);
        String origin = req(path.meta, "source");
        desc(
                card,
                switch (origin) {
                    case "storage" -> "机内文件";
                    case "device" -> "当前设备切片";
                    case "kx", "studio" -> "匹配的电脑副本，机内文件未提供校验值";
                    case "job" -> "PrintDock 任务归档";
                    default -> "手动关联的切片，请核对实际任务与盘号";
                });
        canvas = new TraceView(a, path);
        card.addView(
                canvas,
                FILL,
                dp(
                        Math.min(
                                365,
                                Math.max(
                                        220,
                                        a.getResources().getConfiguration().screenHeightDp / 3))));
        desc(card, "拖动旋转，双指缩放。蓝色为下方层，橙色为选中层。");
        caption = text("", 16, INK, true);
        a.space(card, 15);
        card.addView(caption);
        LinearLayout row = a.row();
        card.addView(row);
        slider = new SeekBar(a);
        slider.setMin(1);
        slider.setMax(path.layers());
        slider.setProgress(live ? 1 : path.layers());
        row.addView(icon(R.drawable.ic_minus, "上一层", BLUE, () -> step(-1)));
        a.grow(row, slider);
        row.addView(icon(R.drawable.ic_plus, "下一层", BLUE, () -> step(1)));
        ghost = check(card, "显示上方层");
        detail = small("");
        card.addView(detail);
        if (live)
            followButton =
                    pair(
                            card,
                            "复位视角",
                            () -> canvas.reset(),
                            "跟随设备",
                            () -> {
                                follow = true;
                                sync();
                            });
        else action(card, "复位视角", false, () -> canvas.reset());
        slider.setOnSeekBarChangeListener(
                new SeekBar.OnSeekBarChangeListener() {
                    public void onProgressChanged(SeekBar v, int n, boolean fromUser) {
                        if (fromUser) {
                            follow = false;
                            sync();
                        }
                    }

                    public void onStartTrackingTouch(SeekBar v) {}

                    public void onStopTrackingTouch(SeekBar v) {}
                });
        ghost.setOnCheckedChangeListener((v, b) -> sync());
        sync();
    }

    private void step(int change) {
        follow = false;
        slider.setProgress(slider.getProgress() + change);
        sync();
    }

    private void sync() {
        if (path == null) return;
        if (live) {
            String error = null;
            int current = status == null ? -1 : status.optInt("current_layer", -1);
            if (status == null || !status.optBoolean("online")) error = "未收到实时状态，仅预览";
            else if (optional(status, "key") == null) error = "设备未报告当前任务，仅预览";
            else if (status.optInt("total_layers") != path.layers()) error = "设备层数与刀路不符，停止跟随";
            else if (current < 1 || current > path.layers()) error = "等待设备提供有效层号";
            followButton.setEnabled(error == null);
            if (error == null && follow) slider.setProgress(current);
            followButton.setText(error == null && follow ? "正在跟随" : "跟随设备");
            heading.setText(
                    error != null
                            ? error
                            : join(
                                    stateName(req(status, "state")),
                                    current + " / " + path.layers() + " 层",
                                    status.isNull("progress")
                                            ? null
                                            : Math.round(status.optDouble("progress")) + "%"));
        } else heading.setText(a.getString(R.string.layer_count, path.layers()));
        int n = slider.getProgress();
        detail.setText(
                path.offsets[n] == path.offsets[n - 1] ? "该层没有可显示的挤出路径。" : "高亮整层刀路，不表示层内喷嘴位置。");
        caption.setText(
                String.format(
                        Locale.CHINA,
                        "第 %d / %d 层    Z %.2f mm",
                        n,
                        path.layers(),
                        path.heights[n - 1]));
        canvas.show(n, ghost.isChecked());
    }
}
