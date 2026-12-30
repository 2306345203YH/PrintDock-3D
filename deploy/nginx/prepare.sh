#!/usr/bin/env bash
# Interactive provisioning on a fresh Ubuntu 24.04 VPS. Never replaces a virtual host.
set -euo pipefail
cd -- "$(dirname -- "$0")"
if [[ $# != 1 || ! $1 =~ ^([0-9]{1,3}\.){3}[0-9]{1,3}$ ]]; then
  echo "Usage: sudo bash prepare.sh PUBLIC_IPV4" >&2
  exit 2
fi
ip=$1
[[ $EUID == 0 ]] || { echo 'Run as root' >&2; exit 2; }
for x in nginx sshd python3 htpasswd openssl ss; do command -v "$x" >/dev/null; done
[[ ! -e /etc/nginx/printdock && ! -e /etc/nginx/sites-enabled/zz-printdock.conf ]] || { echo 'Existing PrintDock deployment. Stop.' >&2; exit 1; }
[[ -z $(ss -Hlt 'sport = :443') ]] || { echo 'Port 443 already in use. Use a dedicated VPS.' >&2; exit 1; }
systemctl is-active --quiet nginx
systemctl is-active --quiet ssh
nginx -t
sshd -t
mkdir -p /opt/printdock /var/www/printdock-acme/.well-known/acme-challenge
python3 -m venv /opt/printdock/certbot
/opt/printdock/certbot/bin/pip install --upgrade 'certbot>=5.4'
site=/etc/nginx/conf.d/printdock-acme.conf
tmp=$(mktemp)
trap 'rm -f -- "$tmp"' EXIT
cat >"$tmp" <<EOF
server {
    listen 80;
    server_name $ip;
    location ^~ /.well-known/acme-challenge/ { root /var/www/printdock-acme; }
    location / { return 404; }
}
EOF
if [[ -e $site || -L $site ]]; then
    cmp -s "$site" "$tmp" || { echo "Refusing to overwrite $site" >&2; exit 1; }
else
    install -m 644 "$tmp" "$site"
    if ! nginx -t; then rm -f -- "$site"; exit 1; fi
fi
systemctl reload nginx
/opt/printdock/certbot/bin/certbot certonly --preferred-profile shortlived \
    --webroot --webroot-path /var/www/printdock-acme --ip-address "$ip" --cert-name printdock \
    --config-dir /etc/letsencrypt-printdock --work-dir /opt/printdock/acme-work --logs-dir /opt/printdock/acme-logs
openssl x509 -in /etc/letsencrypt-printdock/live/printdock/fullchain.pem -noout -checkip "$ip" | grep -Fq 'does match certificate'
for file in printdock-renew.service printdock-renew.timer; do
    dest="/etc/systemd/system/$file"
    if [[ -e $dest || -L $dest ]]; then cmp -s "$file" "$dest" || exit 1; else install -m 644 "$file" "$dest"; fi
done
systemctl daemon-reload
systemctl enable --now printdock-renew.timer
printf 'Verify this SSH host key from your provider console and use it on the Windows PC:\n'
cat /etc/ssh/ssh_host_ed25519_key.pub
