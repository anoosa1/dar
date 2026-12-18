{ pkgs, module, desktop, launchers, dar }:
let
  browser = pkgs.writeShellScript "capture-app-url" ''
    test "$#" = 1 || exit 1
    printf '%s\n' "$1" > "$HOME/app-url"
  '';
  setup = pkgs.writeText "desktop-setup.py" ''
    import http.client, json, pathlib, secrets
    api = http.client.HTTPConnection("127.0.0.1", 4311)
    headers = {"Origin": "https://localhost", "Content-Type": "application/json"}
    def post(path, data):
        api.request("POST", "/api/v1/" + path, json.dumps(data), headers)
        reply = api.getresponse()
        assert reply.status in (200, 201), reply.status
        if reply.getheader("Set-Cookie"):
            headers["Cookie"] = reply.getheader("Set-Cookie").split(";")[0]
        return json.load(reply)
    token = pathlib.Path("/var/lib/dar/secrets/bootstrap-token").read_text().strip()
    headers["X-CSRF-Token"] = post("auth/setup", dict(username="admin", password=secrets.token_urlsafe(32),
        displayName="Fixture", bootstrapToken=token))["csrfToken"]
    movie = pathlib.Path("/tmp/video.mp4")
    assert movie.stat().st_size > 8 * 1024**2
    transfer = post("files/uploads", dict(name="movie.mp4", parentId="", size=movie.stat().st_size, mediaType="video/mp4"))
    headers["Content-Type"] = "application/octet-stream"
    api.request("PUT", "/api/v1/files/uploads/" + transfer["id"], movie.read_bytes(), headers)
    reply = api.getresponse()
    assert reply.status == 200, reply.status
    reply.read()
    headers["Content-Type"] = "application/json"
    pathlib.Path("/run/password").write_text(post("auth/app-passwords", dict(label="VM", scope="write"))["secret"])
  '';
in pkgs.testers.runNixOSTest {
  name = "dar-desktop-fuse";
  nodes.machine = { ... }: {
    imports = [ module ];
    virtualisation.memorySize = 3072;
    virtualisation.cores = 4;
    services.dar = { enable = true; package = dar; origin = "https://localhost"; desktopSocket = true; };
    users.users.reader = { isNormalUser = true; uid = 1000; linger = true; };
    programs.fuse.enable = true;
    boot.kernelModules = [ "fuse" ];
    systemd.packages = [ desktop ];
    environment.systemPackages = [ desktop pkgs.python3 pkgs.openssl pkgs.ffmpeg-headless pkgs.mc pkgs.util-linux ]
      ++ builtins.attrValues launchers;
    services.nginx = {
      enable = true;
      virtualHosts.localhost = {
        onlySSL = true;
        sslCertificate = "/run/desktop.crt";
        sslCertificateKey = "/run/desktop.key";
        locations."/".proxyPass = "http://127.0.0.1:4311";
      };
    };
    systemd.services.nginx.requires = [ "fixture-cert.service" ];
    systemd.services.nginx.after = [ "fixture-cert.service" ];
    systemd.services.fixture-cert = {
      serviceConfig.Type = "oneshot";
      script = ''
      ${pkgs.openssl}/bin/openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=localhost \
        -addext subjectAltName=DNS:localhost -addext basicConstraints=CA:FALSE \
        -keyout /run/desktop.key -out /run/desktop.crt
        chown nginx /run/desktop.key
      '';
    };
    system.stateVersion = "26.05";
  };
  testScript = ''
    import json
    machine.wait_for_unit("dar.service")
    machine.wait_for_unit("nginx.service")
    machine.wait_for_unit("user@1000.service")
    machine.wait_until_succeeds("curl -sf https://localhost/api/v1/auth/status --cacert /run/desktop.crt", timeout=90)
    machine.succeed("ffmpeg -loglevel error -f lavfi -i testsrc2=size=1280x720:rate=24 -t 30 -c:v mpeg4 -q:v 3 /tmp/video.mp4")
    machine.succeed("umask 077; python ${setup}")
    def user(cmd):
        import shlex
        return machine.succeed("su - reader -c " + shlex.quote("export XDG_RUNTIME_DIR=/run/user/1000; " + cmd))
    user("systemctl --user start dar-desktop")
    machine.wait_until_succeeds("test -S /run/user/1000/dar/control")
    user("test ! -r /var/lib/dar")
    previous = {"revision": 0}
    for revision, extra in enumerate(["", " --local /run/dar-desktop/files"]):
        machine.succeed("su - reader -c 'XDG_RUNTIME_DIR=/run/user/1000 dar-desktop connect https://localhost admin --ca /run/desktop.crt" + extra + "' </run/password")
        user("dar-desktop mount && mountpoint Dar/Cloud")
        user("stat Dar/Cloud/movie.mp4 && ! touch Dar/Cloud/denied")
        user("dar-desktop status | grep -F '\"bodyRequests\":0'")
        user("cd Dar/Cloud && (sleep 2; printf '\\0330') | TERM=xterm timeout 6 script -qec 'stty cols 120 rows 30; mc -u' /tmp/browse || true")
        machine.succeed("grep -aF movie.mp4 /tmp/browse >/dev/null")
        user("ffmpeg -loglevel error -ss 25 -i Dar/Cloud/movie.mp4 -frames:v 2 -f null -")
        user("cmp /tmp/video.mp4 Dar/Cloud/movie.mp4")
        saved = json.loads(user(f"printf 'VM save {revision}' | dar-notes save VM.md {previous['revision']}"))
        assert saved["revision"] == previous["revision"] + 1
        assert saved["id"] == previous.get("id", saved["id"])
        user(f"grep -Fx 'VM save {revision}' Dar/Synced/docs/notes/VM.md")
        user(f"dar-notes read VM.md | grep -F 'VM save {revision}'")
        user("dar-desktop unmount && dar-desktop mount --write")
        # One file descriptor and one explicit fsync. Redirecting a shell
        # builtin can close a duplicate and flush the truncation separately.
        user(f"""python -c "import os; f=open('Dar/Cloud/docs/notes/VM.md','wb'); f.write(b'Cloud {revision}'); f.flush(); os.fsync(f.fileno()); f.close()" """)
        previous = json.loads(user("dar-notes read VM.md"))
        assert previous["id"] == saved["id"] and previous["revision"] == saved["revision"] + 1
        assert previous["text"] == f"Cloud {revision}"
        if revision == 0:
            for name in ${builtins.toJSON (builtins.attrNames launchers)}:
                app = name.removeprefix("dar-")
                route = "" if app == "files" else app
                user(f"BROWSER=${browser} {name} && grep -Fx https://localhost/{route} app-url")
        user("dar-desktop logout && ! mountpoint Dar/Cloud")
    machine.succeed("rm /run/password")
  '';
}
