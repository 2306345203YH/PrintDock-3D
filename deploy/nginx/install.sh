#!/usr/bin/env bash
# Ubuntu 24.04, run once using Bash. Input lines: public key, proxy secret, bcrypt.
set -euo pipefail
set +x
umask 077
export LC_ALL=C
cd -- "$(dirname -- "$0")"

die() { printf 'PrintDock: %s\n' "$*" >&2; exit 1; }
[[ $# -ge 2 && $# -le 3 ]] || die 'Usage: bash install.sh DOMAIN PORT [CERT_NAME]'
domain=$1
port=$2
cert=${3:-$domain}
[[ $domain =~ ^([0-9]{1,3}\.){3}[0-9]{1,3}$ ]] || die 'Expected IPv4 address'
[[ $cert =~ ^[a-zA-Z0-9][a-zA-Z0-9.-]*$ ]] || die 'Invalid certificate name'
[[ $port =~ ^[1-9][0-9]{1,4}$ ]] && (( port == 443 || (port >= 1024 && port <= 65535 && port != 18766) )) || die 'Invalid HTTPS port'
host=$domain
if [[ $port != 443 ]]; then host=$domain:$port; fi

IFS= read -r pub || die 'Missing SSH public key'
IFS= read -r key || die 'Missing proxy secret'
IFS= read -r hash || [[ -n $hash ]] || die 'Missing bcrypt hash'
pub=${pub%$'\r'}
key=${key%$'\r'}
hash=${hash%$'\r'}
[[ $pub =~ ^ssh-ed25519[[:blank:]]+([A-Za-z0-9+/]{68})([[:blank:]].*)?$ ]] || die 'Expected one SSH Ed25519 public key'
pub="ssh-ed25519 ${BASH_REMATCH[1]}"
printf '%s\n' "$pub" | ssh-keygen -lf - >/dev/null || die 'Invalid SSH public key'
[[ $key =~ ^[a-f0-9]{64}$ ]] || die 'Expected a 64-digit lowercase hex proxy secret'
[[ $hash =~ ^\$2[by]\$[0-9]{2}\$[./A-Za-z0-9]{53}$ ]] || die 'Expected bcrypt without username'

[[ $EUID == 0 && -f printdock.nginx.in && -f sshd.conf ]] || die 'Run as root with both templates'
dir=/etc/nginx/printdock
site=/etc/nginx/sites-enabled/zz-printdock.conf
match=/etc/ssh/sshd_config.d/90-printdock.conf
keys=/etc/ssh/printdock.keys
for file in "$dir" "$site" "$match" "$keys"; do
    [[ ! -e $file && ! -L $file ]] || die "Already exists: $file"
done
if getent passwd printdock >/dev/null || getent group printdock >/dev/null; then die 'Account or group already exists'; fi
getent group www-data >/dev/null || die 'Expected Ubuntu Nginx worker group www-data'
systemctl is-active --quiet ssh || die 'ssh.service not active'
systemctl is-active --quiet nginx || die 'nginx.service not active'
if [[ $port != 443 && -n $(ss -Hlt "sport = :$port") ]]; then die 'HTTPS port already in use'; fi
[[ -z $(ss -Hlt "sport = :18766") ]] || die 'Tunnel port already in use'
chain="/etc/letsencrypt-printdock/live/$cert/fullchain.pem"
openssl x509 -in "$chain" -noout -checkend 0 >/dev/null || die 'Certificate missing or expired'
openssl x509 -in "$chain" -noout -checkip "$domain" | grep -Fq 'does match certificate' || die 'Certificate IP mismatch'
nginx -t
sshd -t
root_before=$(sshd -T -C user=root,host=localhost,addr=127.0.0.1)

added_user=0
activated=0
rollback() {
    set +e
    rm -f -- "$site" "$match" "$keys" "$dir/htpasswd" "$dir/key.conf"
    rmdir -- "$dir"
    if (( activated )); then
        nginx -t && systemctl reload nginx
        sshd -t && systemctl reload ssh
    fi
    if (( added_user )); then userdel printdock; fi
    printf 'Installation failed. Check rollback output above.\n' >&2
}
mkdir -m 710 "$dir"
trap rollback EXIT
chgrp www-data "$dir"
printf 'operator:%s\n' "$hash" > "$dir/htpasswd"
chown root:www-data "$dir/htpasswd"
chmod 640 "$dir/htpasswd"
printf 'proxy_set_header X-PrintDock-Key "%s";\n' "$key" > "$dir/key.conf"
unset key hash
sed -e "s/@HOST@/$host/g" -e "s/@DOMAIN@/$domain/g" -e "s/@PORT@/$port/g" -e "s/@CERT@/$cert/g" printdock.nginx.in > "$site"
test_log=$(nginx -t 2>&1) || die "$test_log"
[[ $test_log != *"conflicting server name \"$domain\""* ]] || die 'Nginx reported conflicting server names'
nginx -T 2>/dev/null | grep -Fx "# configuration file $site:" >/dev/null || die 'Nginx did not load the new site'

useradd --system --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin printdock
added_user=1
install -m 600 sshd.conf "$match"
sshd -t
[[ $(sshd -T -C user=root,host=localhost,addr=127.0.0.1) == "$root_before" ]] || die 'Unexpected SSH policy change for root'
effective=$(sshd -T -C user=printdock,host=localhost,addr=127.0.0.1)
for rule in "authorizedkeysfile $keys" 'maxsessions 0' 'gatewayports no' 'allowtcpforwarding remote' 'permitlisten 127.0.0.1:18766' 'allowstreamlocalforwarding no'; do
    grep -Fxiq "$rule" <<< "$effective" || die "Missing effective SSH restriction: $rule"
done
printf 'restrict,port-forwarding,permitlisten="127.0.0.1:18766" %s\n' "$pub" > "$keys"
chmod 644 "$keys"
activated=1
systemctl reload ssh
systemctl reload nginx
trap - EXIT
printf 'PrintDock site installed at https://%s/ (SSH user printdock, web user operator)\n' "$host"
