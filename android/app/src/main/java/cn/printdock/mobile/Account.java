package cn.printdock.mobile;

import static cn.printdock.mobile.Data.*;
import static cn.printdock.mobile.Screen.*;

import android.net.Uri;
import android.text.InputType;
import android.widget.*;

import org.json.*;

import java.util.*;

final class Account extends Page {
    Account(MainActivity a) {
        super(a, "我的工作台", 4, true);
        tool(R.drawable.ic_refresh_cw, "刷新", this::activated);
    }

    @Override
    void activated() {
        render();
        fetch(
                api::dashboard,
                d -> {
                    a.dashboard = d;
                    render();
                },
                e -> failed(e, this::activated));
    }

    private void render() {
        clear();
        LinearLayout service = card();
        label(service, api.server);
        desc(service, "operator  ·  PrintDock " + BuildConfig.VERSION_NAME);
        boolean admin = a.managed();
        a.space(service, 10);
        service.addView(badge(admin ? "设备管理已授权" : "常规打印权限", admin ? GREEN : BLUE));
        if (!admin) {
            section("授权手机管理");
            LinearLayout pairing = card();
            desc(pairing, "日常打印不需要配对。要接入新设备或管理账号，请在电脑端右上角点盾牌，生成一次性配对码。");
            EditText code =
                    input(
                            pairing,
                            "配对码",
                            "输入 12 位配对码",
                            InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS);
            action(
                    pairing,
                    "配对并授权",
                    true,
                    () -> {
                        String key = value(code).replace(" ", "").replace("-", "");
                        if (!key.matches("(?i)[a-f0-9]{12}")) {
                            code.setError("请填写 12 位配对码");
                            return;
                        }
                        a.hideKeys();
                        a.task(
                                "正在验证配对码",
                                () -> {
                                    String token =
                                            api.post("/api/mobile/pair", obj("code", key))
                                                    .getString("token");
                                    if (!token.matches("[0-9a-f]{32}"))
                                        throw new Files.Problem("配对响应无效");
                                    api.grant = token;
                                    return api.dashboard();
                                },
                                d -> {
                                    a.dashboard = d;
                                    a.tab(4);
                                });
                    });
        } else {
            section("设备与账号");
            LinearLayout connections = card();
            link(
                    connections,
                    R.drawable.ic_radar,
                    "添加打印机",
                    "局域网发现、设备接入",
                    () -> a.open(new ConnectPage(a)));
            link(
                    connections,
                    R.drawable.ic_users,
                    "连接拓竹账号",
                    "可分别登录多个账号",
                    () -> a.open(new BambuLogin(a)));
            if (!list(a.dashboard, "accounts").isEmpty()) {
                link(
                        connections,
                        R.drawable.ic_refresh_cw,
                        "同步全部账号",
                        null,
                        () ->
                                a.task(
                                        "正在同步",
                                        () -> {
                                            for (JSONObject account : list(a.dashboard, "accounts"))
                                                api.post(accountPath(account) + "/refresh", obj());
                                            return api.dashboard();
                                        },
                                        d -> {
                                            a.dashboard = d;
                                            render();
                                        }));
            }
            for (JSONObject item : list(a.dashboard, "accounts")) {
                LinearLayout acc = card();
                label(acc, req(item, "email"));
                desc(acc, join(optional(item, "region"), integer(item, "printer_count") + " 台设备"));
                String base = accountPath(item);
                link(acc, R.drawable.ic_history, "云打印历史", null, () -> history(base));
                pair(
                        acc,
                        "移除账号",
                        () ->
                                confirm(
                                        "移除账号？",
                                        req(item, "email") + " 在此电脑上的会话将被移除。",
                                        "移除",
                                        () ->
                                                a.task(
                                                        "移除账号",
                                                        () -> api.call(base, "DELETE", null),
                                                        r -> activated())),
                        "同步设备",
                        () ->
                                a.task(
                                        "同步设备",
                                        () -> api.post(base + "/refresh", obj()),
                                        r -> activated()));
            }
            if (a.dashboard.optBoolean("paired")) {
                desc(service, "最长 8 小时，重启电脑端或退出后需重新授权。");
                action(
                        service,
                        "撤销本次授权",
                        false,
                        () ->
                                confirm(
                                        "撤销管理权限？",
                                        "仍可查看状态和提交打印任务。",
                                        "撤销",
                                        () ->
                                                a.task(
                                                        "正在撤销",
                                                        () -> {
                                                            api.post("/api/mobile/revoke", null);
                                                            api.grant = null;
                                                            return api.dashboard();
                                                        },
                                                        d -> {
                                                            a.dashboard = d;
                                                            a.tab(4);
                                                        })));
            }
        }
        LinearLayout end = card();
        link(end, R.drawable.ic_folder_open, "导入模型", "3MF、STL 或 ZIP 文件", a::pick);
        link(end, R.drawable.ic_search, "浏览模型网站", "网站账号独立登录", () -> a.catalog(null));
        link(end, R.drawable.ic_shield_check, "隐私与组件许可", null, this::about);
        action(
                        end,
                        "退出并切换服务器",
                        false,
                        () ->
                                confirm(
                                        "退出打印工作台？",
                                        "将清除此手机的工作台登录信息，不会停止机器或退出第三方模型网站。",
                                        "退出",
                                        a::logout))
                .setTextColor(RED);
    }

    private String accountPath(JSONObject account) {
        return "/api/accounts/" + Uri.encode(req(account, "id"));
    }

    private void history(String base) {
        a.task(
                "读取最近任务",
                () -> api.array(base + "/history"),
                data -> {
                    List<JSONObject> jobs = list(data);
                    List<String> titles = new ArrayList<>();
                    for (JSONObject j : jobs)
                        titles.add(
                                join(
                                        optional(j, "title"),
                                        optional(j, "device"),
                                        optional(j, "start"),
                                        j.optBoolean("can_import") ? "可导入" : "无文件"));
                    choose(
                            "云打印历史",
                            titles,
                            i -> {
                                JSONObject j = jobs.get(i);
                                if (!j.optBoolean("can_import")) {
                                    a.notifyUser("云端没有可导入的文件");
                                    return;
                                }
                                confirm(
                                        "导入云端工程？",
                                        req(j, "title"),
                                        "导入",
                                        () ->
                                                a.task(
                                                        "下载到电脑",
                                                        () -> {
                                                            JSONObject f =
                                                                    api.post(
                                                                            base
                                                                                    + "/history/"
                                                                                    + Uri.encode(
                                                                                            req(
                                                                                                    j,
                                                                                                    "id"))
                                                                                    + "/import",
                                                                            obj());
                                                            a.library = api.library();
                                                            return f;
                                                        },
                                                        a::imported));
                            });
                });
    }

    private void about() {
        a.task(
                "加载许可",
                () -> {
                    try (java.io.InputStream in = a.getAssets().open("lucide-LICENSE.txt");
                            java.io.ByteArrayOutputStream out =
                                    new java.io.ByteArrayOutputStream()) {
                        Files.copy(in, out, 65536);
                        return out.toString("UTF-8");
                    }
                },
                license ->
                        new android.app.AlertDialog.Builder(a)
                                .setTitle("PrintDock " + BuildConfig.VERSION_NAME)
                                .setMessage(
                                        "本机只在勾选时加密保存工作台密码。服务与模型经过你指定的 HTTPS"
                                                + " 服务器。模型网站在独立浏览环境中运行，公用手机请分别退出网站账号。\n\n"
                                                + "Lucide Icons\n"
                                                + license)
                                .setPositiveButton("关闭", null)
                                .show());
    }
}

final class BambuLogin extends Page {
    private final List<String> regions =
            Arrays.asList("China", "AsiaPacific", "Europe", "NorthAmerica", "Other");
    private final List<String> labels = Arrays.asList("中国大陆", "亚太", "欧洲", "北美", "其他");
    private int region;

    BambuLogin(MainActivity a) {
        super(a, "连接拓竹账号", 4, false);
        form();
    }

    private void form() {
        clear();
        notice("账号密码和验证码会经过你的 HTTPS 服务器。请仅使用自己的服务器，或直接在电脑上登录。");
        LinearLayout card = card();
        choice(
                card,
                "账号区域",
                labels.get(region),
                () ->
                        choose(
                                "账号区域",
                                labels,
                                i -> {
                                    region = i;
                                    form();
                                }));
        EditText email =
                input(
                        card,
                        "邮箱或手机号",
                        "输入拓竹账号",
                        InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_EMAIL_ADDRESS);
        EditText password = password(card, "密码", "验证码登录可留空");
        pair(
                card,
                "发送验证码",
                () -> login(email, password, true),
                "密码登录",
                () -> login(email, password, false));
    }

    private void login(EditText account, EditText password, boolean code) {
        if (value(account).isEmpty() || !code && password.length() == 0) {
            a.error("请填写账号及所选登录方式需要的信息");
            return;
        }
        JSONObject data =
                obj(
                        "email",
                        value(account),
                        "region",
                        regions.get(region),
                        "login_method",
                        code ? "code" : "password");
        if (!code) put(data, "password", password.getText().toString());
        password.setText("");
        a.hideKeys();
        a.task(code ? "正在请求验证码" : "正在登录", () -> api.post("/api/bambu/login", data), this::reply);
    }

    private void reply(JSONObject r) {
        if (r.optBoolean("ok")) {
            a.notifyUser("账号已连接");
            a.back();
            return;
        }
        String method = req(r, "challenge");
        clear();
        LinearLayout card = card();
        label(card, req(r, "message"));
        EditText code = password(card, method.equals("two_factor") ? "验证器动态码" : "验证码", "请输入验证码");
        action(
                card,
                "验证登录",
                true,
                () -> {
                    String text = value(code);
                    if (text.length() < 4) {
                        code.setError("请填写有效验证码");
                        return;
                    }
                    code.setText("");
                    a.hideKeys();
                    a.task(
                            "正在验证",
                            () -> api.post("/api/bambu/verify", obj("code", text)),
                            this::reply);
                });
        action(card, "重新登录", false, this::form);
    }
}

final class ConnectPage extends Page {
    private final JSONObject linkDevice;
    private final LinearLayout form;
    private final List<String> modes =
            Arrays.asList("拓竹 LAN", "快造 U1", "纵维立方 KX", "Moonraker", "OctoPrint");
    private int mode;
    private TextView service;

    ConnectPage(MainActivity a) {
        this(a, null);
    }

    ConnectPage(MainActivity a, JSONObject device) {
        super(a, device == null ? "添加打印机" : "绑定局域网", 4, false);
        linkDevice = device;
        if (device == null)
            service =
                    choice(
                            body,
                            "接入方式",
                            modes.get(0),
                            () ->
                                    choose(
                                            "选择接入方式",
                                            modes,
                                            i -> {
                                                mode = i;
                                                service.setText(modes.get(i));
                                                showForm(null);
                                            }));
        else label(body, printerName(device));
        a.space(body, 15);
        form = a.column();
        body.addView(form);
        showForm(null);
    }

    private void showForm(JSONObject candidate) {
        form.removeAllViews();
        if (linkDevice == null) {
            if (mode == 0) {
                action(form, "在电脑所在局域网发现拓竹设备", false, () -> discover("/api/lan/discover", obj()));
                JSONArray networks = a.dashboard.optJSONArray("interfaces");
                if (networks != null && networks.length() > 0)
                    action(
                            form,
                            "按电脑网卡查找",
                            false,
                            () -> {
                                List<String> choices = new ArrayList<>();
                                for (int i = 0; i < networks.length(); i++)
                                    choices.add(networks.optString(i));
                                choose(
                                        "选择电脑的局域网网卡",
                                        choices,
                                        i ->
                                                discover(
                                                        "/api/lan/subnet-scan",
                                                        obj("cidr", choices.get(i) + "/24")));
                            });
            }
            if (mode == 2)
                action(form, "查找 Kobra X", false, () -> discover("/api/anycubic/discover", obj()));
        }
        EditText host =
                input(
                        form,
                        mode == 0 || mode == 2 ? "局域网 IP" : "本地服务地址",
                        mode == 0 || mode == 2 ? "打印机局域网地址" : "http://局域网地址:端口",
                        InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_URI);
        if (candidate != null) {
            host.setText(req(candidate, "host"));
            host.setEnabled(false);
        }
        if (mode == 2) {
            action(
                    form,
                    "接入 Kobra X",
                    true,
                    () -> connect("/api/printers/anycubic", obj("host", value(host))));
            return;
        }
        if (linkDevice != null) {
            EditText code = password(form, "LAN 访问码", "从机器网络设置中获取");
            action(
                    form,
                    "保存连接",
                    true,
                    () ->
                            connect(
                                    "/api/bambu/link-printer",
                                    obj(
                                            "printer_id",
                                            req(linkDevice, "id"),
                                            "host",
                                            value(host),
                                            "access_code",
                                            value(code))));
            return;
        }
        EditText name = input(form, "设备名称", "可选", InputType.TYPE_CLASS_TEXT);
        if (candidate != null && optional(candidate, "name") != null)
            name.setText(req(candidate, "name"));
        if (mode == 0) {
            EditText serial = input(form, "设备序列号", "请输入机身序列号", InputType.TYPE_CLASS_TEXT);
            if (candidate != null && !candidate.isNull("serial_masked"))
                serial.setHint("已匹配 " + req(candidate, "serial_masked"));
            EditText code = password(form, "LAN 访问码", "从机器网络设置中获取");
            action(
                    form,
                    "保存拓竹设备",
                    true,
                    () -> {
                        JSONObject data =
                                obj(
                                        "name",
                                        value(name),
                                        "host",
                                        value(host),
                                        "serial",
                                        value(serial),
                                        "access_code",
                                        value(code));
                        if (candidate != null)
                            put(data, "candidate_id", req(candidate, "candidate_id"));
                        connect("/api/printers/manual", data);
                    });
            if (candidate != null
                    && candidate.optBoolean("studio_lan_bound")
                    && !candidate.optBoolean("printdock_registered")) {
                action(
                        form,
                        "使用 Studio 已存连接",
                        false,
                        () ->
                                confirm(
                                        "接入匹配设备？",
                                        req(candidate, "host"),
                                        "接入",
                                        () ->
                                                connect(
                                                        "/api/printers/import-bambu-studio-lan",
                                                        obj(
                                                                "candidate_id",
                                                                req(candidate, "candidate_id")))));
            }
        } else {
            EditText type = input(form, "机型", "请输入机型", InputType.TYPE_CLASS_TEXT);
            if (mode == 1) {
                type.setText(U1);
                type.setEnabled(false);
                name.setText(R.string.u1_label);
            }
            EditText secret = password(form, "API Key", "未启用鉴权时可留空");
            action(
                    form,
                    "保存设备",
                    true,
                    () ->
                            connect(
                                    "/api/printers/http-adapter",
                                    obj(
                                            "adapter",
                                            mode == 4 ? "octoprint" : "moonraker",
                                            "base_url",
                                            value(host),
                                            "name",
                                            value(name),
                                            "model",
                                            value(type),
                                            "api_key",
                                            value(secret))));
        }
    }

    private void connect(String path, JSONObject data) {
        a.hideKeys();
        a.task(
                "验证设备连接",
                () -> {
                    api.post(path, data);
                    return api.dashboard();
                },
                d -> {
                    a.dashboard = d;
                    a.tab(0);
                    a.notifyUser("已登记，正在读取设备状态");
                });
    }

    private void discover(String endpoint, JSONObject payload) {
        a.task(
                "查找局域网设备",
                () -> api.post(endpoint, payload),
                response -> {
                    List<JSONObject> devices = list(response, "devices");
                    List<String> titles = new ArrayList<>();
                    for (JSONObject d : devices)
                        titles.add(
                                join(
                                        optional(d, "name"),
                                        optional(d, "host"),
                                        optional(d, "serial_masked"),
                                        d.optBoolean("printdock_registered") ? "已登记" : null));
                    choose(
                            "发现的设备",
                            titles,
                            i -> {
                                JSONObject p = devices.get(i);
                                if (p.optBoolean("printdock_registered")) a.notifyUser("设备已登记");
                                else showForm(p);
                            });
                });
    }
}
