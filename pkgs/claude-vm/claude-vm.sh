# Launcher of the claude-vm virtual machine. apps/agent-vm.nix puts the
# variables written as @name@ in and wraps it. Usage: docs/AGENT-VM.md
#
# Three processes, each with only what it needs:
#   gateway  has the network and the Claude login, but no files
#   QEMU     has the VM's disk, but an empty network namespace; its only way
#            out is the gateway's socket
#   this     has your files; it hands the VM a copy of the project and takes a
#            git bundle back, and never runs or checks out anything from it

guest=@guest@
gateway=@gateway@
qemu=@qemu@
qemu_store_args=@qemuStoreArgs@
ca_bundle=@caBundle@
attached_nets=@attachedNets@
non_public_nets=@nonPublicNets@
token_file=@tokenFile@

cache=${XDG_CACHE_HOME:-$HOME/.cache}/claude-vm
max_result=$((2 * 1024 * 1024 * 1024))

usage() {
  cat <<'EOF'
Usage: claude-vm [options] [--] [arguments for claude]

Runs Claude Code in a throwaway virtual machine on a copy of the current
project. The result comes back as git branches sandbox/<session>/...

  --allow HOST[:PORT]  open one host (*.HOST: its subdomains); repeatable
  --internet           open the public internet (never this machine or the LAN)
  --memory SIZE        memory of the VM in GiB (default 6)
  --shell              open a shell in the VM instead of Claude
  --resume SESSION     continue a session whose work did not come back
EOF
}

say() { printf 'claude-vm: %s\n' "$*" >&2; }
die() { say "$@"; exit 1; }

allow=() internet=false memory=6 shell=false resume=
while [ $# -gt 0 ]; do
  case $1 in
    --allow) allow+=("${2:?--allow needs a host}"); shift 2 ;;
    --internet) internet=true; shift ;;
    --memory) memory=${2:?--memory needs a size}; memory=${memory%G}; shift 2 ;;
    --shell) shell=true; shift ;;
    --resume) resume=${2:?--resume needs a session}; shift 2 ;;
    -h | --help) usage; exit ;;
    --) shift; break ;;
    *) break ;;
  esac
done

[[ $memory =~ ^[1-9][0-9]*$ ]] || die "--memory needs a whole number of GiB"
for host in "${allow[@]}"; do
  [[ $host =~ ^(\*\.)?[A-Za-z0-9._-]+(:[0-9]+)?$ ]] || die "not a host name: $host"
done
[ -w /dev/kvm ] || die "/dev/kvm is not available"
available=$(awk '/^MemAvailable/ { print int($2 / 1048576) }' /proc/meminfo)
[ "$available" -gt "$memory" ] ||
  die "only $available GiB of memory is free, the VM wants $memory; close something or use --memory"
if [ ! -r "$token_file" ] || [ "$(<"$token_file")" = unset ]; then
  $shell || die "no Claude login for the VM yet, see \"First use\" in /etc/nixos/docs/AGENT-VM.md"
fi

# ---- Session directory ----

mkdir -p "$cache/images" "$cache/sessions"
chmod 700 "$cache"
exec 6>"$cache/lock" # one launcher at a time until the new session is locked
flock 6
if [ -n "$resume" ]; then
  id=$resume
  [[ $id =~ ^[0-9-]+$ && -e $cache/sessions/$id/ready ]] || die "no such session: $id"
else
  id=$(date +%Y%m%d-%H%M%S)
  until mkdir "$cache/sessions/$id" 2>/dev/null; do
    sleep 1
    id=$(date +%Y%m%d-%H%M%S)
  done
fi
session=$cache/sessions/$id
repo=$session/repo.git
exec 8>"$session/lock"
flock -n 8 || die "session $id is already running"

for other in "$cache"/sessions/*/; do
  other=$(basename "$other")
  if [ "$other" != "$id" ] && flock -n "$cache/sessions/$other/lock" true 2>/dev/null; then
    if [ -e "$cache/sessions/$other/ready" ]; then
      say "the work of session $other never came back: claude-vm --resume $other (or delete $cache/sessions/$other)"
    else
      rm -rf "${cache:?}/sessions/$other" # stopped before the VM had started
    fi
  fi
done

exec 6>&-

run=${XDG_RUNTIME_DIR:?}/claude-vm/$id # in memory, so the key never hits the disk
mkdir -p "$run/sock"
chmod 700 "$run"

pids=()
keep=false
# shellcheck disable=SC2329 # called by the trap
cleanup() {
  for pid in "${pids[@]}"; do
    kill "$pid" 2>/dev/null || continue
    while kill -0 "$pid" 2>/dev/null; do sleep 0.05; done
  done
  rm -rf "$run"
  if $keep; then
    say "the session is kept, try again with: claude-vm --resume $id"
  else
    rm -rf "$session"
  fi
}
trap cleanup EXIT
trap 'exit 130' INT TERM HUP

# ---- Project: a snapshot commit in a separate repository ----

# For repositories the VM had a say in: no hooks, filters or settings of yours.
isolated_git() {
  GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null \
    git -c core.hooksPath=/dev/null -c transfer.fsckObjects=true "$@"
}

if [ -z "$resume" ]; then
  here=$(pwd -P)
  if top=$(git rev-parse --show-toplevel 2>/dev/null); then
    kind=git
    subdir=$(git rev-parse --show-prefix)
  else
    kind=folder top=$here subdir=
  fi
  case $HOME/ in "$top"/* | "${top%/}"/*) die "$top contains your home directory; start in a project" ;; esac
  printf '%s' "$kind" >"$session/kind"
  printf '%s' "$top" >"$session/top"
  printf '%s' "$subdir" >"$session/subdir"

  export GIT_AUTHOR_NAME=claude-vm GIT_AUTHOR_EMAIL=claude-vm@localhost
  export GIT_COMMITTER_NAME=claude-vm GIT_COMMITTER_EMAIL=claude-vm@localhost
  message="Your files as they were handed to the VM"
  if [ $kind = git ]; then
    [ "$(git rev-parse --is-shallow-repository)" = false ] ||
      die "this is a shallow clone; run git fetch --unshallow first"
    isolated_git init -q --bare -b none --object-format="$(git rev-parse --show-object-format)" "$repo"
    objects=$(git rev-parse --path-format=absolute --git-path objects)
    printf '%s\n' "$objects" >"$repo/objects/info/alternates"
    index=$(git rev-parse --path-format=absolute --git-path index)
    [ ! -e "$index" ] || cp "$index" "$session/index"
    # Your repository's own rules decide what is ignored, but the new objects
    # and the changed index go to the session directory.
    snapshot=$(
      export GIT_INDEX_FILE=$session/index GIT_OBJECT_DIRECTORY=$repo/objects GIT_ALTERNATE_OBJECT_DIRECTORIES=$objects
      git -C "$top" -c core.fsmonitor=false -c advice.addEmbeddedRepo=false add -A
      tree=$(git -C "$top" write-tree)
      if ! head=$(git -C "$top" rev-parse -q --verify HEAD); then
        git -C "$top" commit-tree -m "$message" "$tree"
      elif [ "$tree" = "$(git -C "$top" rev-parse "HEAD^{tree}")" ]; then
        echo "$head"
      else
        git -C "$top" commit-tree -p "$head" -m "$message" "$tree"
      fi
    )
  else
    isolated_git init -q --bare -b none "$repo"
    snapshot=$(
      export GIT_DIR=$repo GIT_WORK_TREE=$top GIT_INDEX_FILE=$session/index
      isolated_git -c advice.addEmbeddedRepo=false add -A
      isolated_git commit-tree -m "$message" "$(isolated_git write-tree)"
    )
  fi
  nested=$(isolated_git -C "$repo" ls-tree -r "$snapshot" | awk -F '\t' '/^160000/ { print $2 }')
  [ -z "$nested" ] || say "not copied, because they are repositories of their own: ${nested//$'\n'/ }"
  printf '%s' "$snapshot" >"$session/snapshot"
  isolated_git -C "$repo" update-ref refs/heads/work "$snapshot"
  isolated_git -C "$repo" bundle create -q "$session/project.bundle" refs/heads/work
fi
kind=$(<"$session/kind") top=$(<"$session/top") subdir=$(<"$session/subdir") snapshot=$(<"$session/snapshot")

# ---- Store image, shared by all sessions until the VM's system changes ----

if [ -z "$resume" ]; then
  image=$cache/images/$(basename "$guest").erofs
  exec 7>"$cache/images/lock"
  flock 7
  if [ ! -e "$image" ]; then
    say "packing the VM's system, only after an update..."
    rm -f "$cache"/images/*.erofs "$cache"/images/*.tmp
    @packStore@
    mv "$image.tmp" "$image"
  fi
  # A hard link, and a garbage collector root for the kernel, so that a kept
  # session still starts after an update.
  ln "$image" "$session/store.erofs"
  exec 7>&-
  nix-store --realise "$guest" --add-root "$session/guest" >/dev/null
  truncate -s 32G "$session/disk.img"
fi
guest=$(readlink -f "$session/guest")

# ---- Gateway ----

refuse=$non_public_nets
if $internet || [ ${#allow[@]} -gt 0 ]; then
  refuse="$refuse, $("$attached_nets")" || die "not started"
fi
gateway_args=(-socket /run/vm/gateway.sock -refuse "$refuse" -allow "$(IFS=,; echo "${allow[*]}")")
! $internet || gateway_args+=(-internet)
login=$token_file
if [ ! -r "$login" ]; then # only with --shell, see above
  login=$run/no-login
  echo unset >"$login"
fi

# setsid: closing the terminal must not end these two before the work is back.
setsid bwrap --unshare-all --share-net --die-with-parent --new-session --clearenv --cap-drop ALL \
  --ro-bind "$gateway" "$gateway" \
  --ro-bind "$ca_bundle" /etc/ssl/certs/ca-certificates.crt \
  --ro-bind "$(readlink -f /etc/resolv.conf)" /etc/resolv.conf \
  --bind "$run/sock" /run/vm \
  "$gateway/bin/claude-vm-gateway" "${gateway_args[@]}" \
  <"$login" >"$run/gateway.log" 2>&1 8>&- &
gateway_pid=$!
pids+=("$gateway_pid")
disown # no job messages from bash when it ends
for _ in $(seq 100); do
  [ ! -S "$run/sock/gateway.sock" ] || break
  kill -0 "$gateway_pid" 2>/dev/null || die "the gateway did not start: $(<"$run/gateway.log")"
  sleep 0.05
done

# ---- Virtual machine ----

ssh-keygen -q -t ed25519 -N '' -C '' -f "$run/key"
kernel_args="$(<"$guest/system/kernel-params") init=$(readlink -f "$guest/system")/init"
kernel_args+=" claude_vm.key=$(cut -d ' ' -f 2 "$run/key.pub") claude_vm.closure=$(readlink -f "$guest/closure")"

# cache=unsafe only skips waiting for the disk; ZFS keeps the order of writes, so
# a kept disk stays readable.
#
# No nested virtualization (vmx, svm): it would hand the VM a large extra part
# of the host kernel to attack.
setsid bwrap --args 9 --unshare-all --die-with-parent --new-session --clearenv --cap-drop ALL \
  --proc /proc --dev /dev --dev-bind /dev/kvm /dev/kvm --tmpfs /tmp \
  --bind "$run/sock" /run/vm \
  --ro-bind "$(readlink -f "$guest/system/kernel")" /vm/kernel \
  --ro-bind "$(readlink -f "$guest/system/initrd")" /vm/initrd \
  --ro-bind "$session/store.erofs" /vm/store.erofs \
  --bind "$session/disk.img" /vm/disk.img \
  "$qemu" \
  -name claude-vm -nodefaults -no-user-config -display none -no-reboot \
  -M microvm,acpi=on,rtc=on,pcie=off,usb=off -accel kvm -cpu host,vmx=off,svm=off -smp 4 -m "${memory}G" \
  -kernel /vm/kernel -initrd /vm/initrd -append "$kernel_args" \
  -chardev stdio,id=console,signal=off -serial chardev:console \
  -drive id=scratch,file=/vm/disk.img,format=raw,if=none,cache=unsafe,discard=unmap \
  -device virtio-blk-device,drive=scratch,serial=scratch \
  -drive id=store,file=/vm/store.erofs,format=raw,if=none,readonly=on \
  -device virtio-blk-device,drive=store,serial=store \
  -netdev user,id=net,ipv6=off,hostfwd=tcp:127.0.0.1:2222-:22 -device virtio-net-device,netdev=net \
  -device virtio-rng-device \
  -sandbox on,obsolete=deny,elevateprivileges=deny,spawn=deny,resourcecontrol=deny \
  9<"$qemu_store_args" </dev/null 8>&- \
  > >(head -c 1000000 >"$session/console.log" && cat >/dev/null) 2>&1 &
vm_pid=$!
pids+=("$vm_pid")
disown

vm_ssh=(
  ssh -F none -i "$run/key" -o IdentitiesOnly=yes -o IdentityAgent=none
  -o ProxyCommand="socat - UNIX-CONNECT:$run/sock/ssh.sock"
  -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o GlobalKnownHostsFile=/dev/null
  -o UpdateHostKeys=no -o ForwardAgent=no -o ForwardX11=no -o ClearAllForwardings=yes
  -o EscapeChar=none -o ServerAliveInterval=20 -o LogLevel=ERROR
)

say "starting the VM (session $id)..."
started=$SECONDS
until "${vm_ssh[@]}" -o ConnectTimeout=5 agent@vm true 2>/dev/null </dev/null; do
  if ! kill -0 "$vm_pid" 2>/dev/null || [ $((SECONDS - started)) -gt 90 ]; then
    tail -n 20 "$session/console.log" | tr -cd '[:print:]\n' >&2
    die "the VM did not start"
  fi
  sleep 0.2
done

if [ -z "$resume" ]; then
  "${vm_ssh[@]}" agent@vm claude-vm-import <"$session/project.bundle" || die "the project could not be copied into the VM"
  rm "$session/project.bundle"
  touch "$session/ready"
fi

# ---- Session ----

# From here on the VM holds work: whatever ends the session, fetch it first.
keep=true

allowed="nothing else"
[ ${#allow[@]} -eq 0 ] || allowed="${allow[*]}"
! $internet || allowed="the public internet"
if $shell; then command=(bash -l); else command=(claude "$@"); fi
remote="cd ~/project/$(printf %q "$subdir") 2>/dev/null || cd ~/project"
remote+="; export CLAUDE_VM_ALLOWED=$(printf %q "$allowed") COLORTERM=$(printf %q "${COLORTERM:-}")"
remote+="; exec $(printf '%q ' "${command[@]}")"
tty=-T
if [ -t 0 ] && [ -t 1 ]; then tty=-t; fi
# In the background, because bash only reacts to signals while it waits like
# this. When the terminal is closed, writing to it would fail, too.
"${vm_ssh[@]}" $tty agent@vm "exec bash -lc $(printf %q "$remote")" <&0 &
session_pid=$!
trap 'kill "$session_pid" 2>/dev/null || true' INT TERM
trap 'exec >/dev/null 2>&1; kill "$session_pid" 2>/dev/null || true' HUP
status=0
wait "$session_pid" || status=$?
while kill -0 "$session_pid" 2>/dev/null; do wait "$session_pid" || status=$?; done

# ---- Result: a git bundle, checked and stored as branches, never checked out ----

kill -0 "$vm_pid" 2>/dev/null || die "the VM stopped before its work was fetched"
say "fetching the result..."
bundle=$session/result.bundle
"${vm_ssh[@]}" agent@vm claude-vm-export </dev/null | head -c "$max_result" >"$bundle" ||
  die "the result could not be fetched"
if [ ! -s "$bundle" ]; then
  say "nothing was changed"
  keep=false
  exit "$status"
fi

# Git also follows a file that says "gitdir: <path>", to any repository here.
[[ $(head -c 16 "$bundle" | tr -d '\0') =~ ^'# v'[23]' git bundle'$ ]] || die "the result is damaged"

prefix=refs/heads/sandbox/$id
isolated_git -C "$repo" fetch -q --no-tags --no-write-fetch-head "$bundle" "+refs/heads/*:$prefix/*" ||
  die "the result is damaged"
[ "$(isolated_git -C "$repo" for-each-ref "$prefix/" | wc -l)" -le 50 ] ||
  die "the VM returned more than 50 branches; look at them in $repo"

if [ "$kind" = git ]; then
  git -C "$top" -c fetch.fsckObjects=true -c protocol.file.allow=always fetch -q --no-tags --no-prune \
    --no-write-fetch-head --no-recurse-submodules --no-auto-maintenance "$repo" "$prefix/*:$prefix/*" ||
    die "the result could not be stored in $top"
else
  # A plain folder has no branches: the result is a new folder next to it,
  # with a copy for each branch.
  copy=$top-sandbox-$id
  mkdir "$copy" || die "the result could not be written to $copy"
  while read -r branch; do
    mkdir -p "$copy/$branch"
    if ! GIT_DIR=$repo isolated_git read-tree --index-output="$session/index" "$prefix/$branch" ||
      ! GIT_DIR=$repo GIT_WORK_TREE=$copy/$branch GIT_INDEX_FILE=$session/index isolated_git checkout-index -q -a -f; then
      rm -rf "$copy"
      die "the result could not be written to $copy"
    fi
  done < <(isolated_git -C "$repo" for-each-ref --format='%(refname:lstrip=4)' "$prefix/")
fi
keep=false

while read -r branch; do
  if [ "$kind" = git ]; then
    say "result in branch sandbox/$id/$branch. Review: git diff ${snapshot:0:12} sandbox/$id/$branch"
  else
    say "result in $copy/$branch. Review: git diff --no-index $top $copy/$branch"
  fi
  isolated_git -C "$repo" diff --no-ext-diff --no-textconv --stat=100 "$snapshot" "$prefix/$branch" >&2
  isolated_git -C "$repo" diff --no-ext-diff --no-textconv --name-only "$snapshot" "$prefix/$branch" >>"$session/changed"
done < <(isolated_git -C "$repo" for-each-ref --format='%(refname:lstrip=4)' "$prefix/")

grep -E '(^"?|/)(\.envrc|flake\.(nix|lock)|(shell|default)\.nix|(CLAUDE|CLAUDE\.local|AGENTS)\.md|\.mcp\.json|\.gitattributes|\.gitmodules|\.pre-commit-config\.yaml|(\.claude|\.vscode|\.idea|\.zed|\.husky|\.githooks|\.devcontainer)/.*)"?$' \
  "$session/changed" | sort -u >"$session/automatic" || true
if [ -s "$session/automatic" ]; then
  say "read these first, your tools load them by themselves when you open or enter the project:"
  sed 's/^/  /' "$session/automatic" >&2
fi
exit "$status"
