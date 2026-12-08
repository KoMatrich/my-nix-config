# Battery-life experiments. Temporary, like apps/nvidia-open-test.nix: once
# the results are in, keep what helped (move it into nvidia.nix /
# system/power.nix / boot.kernelParams) and drop this file + its import.
#
# Background (measured 2026-12-04): ~16-17 W on battery at light use, about
# 2-2.3 h from the 72%-health battery. The GTX 1650 never runtime-suspends
# (driver reports "Runtime D3 status: Not supported", so `finegrained` in
# nvidia.nix does nothing), and the firmware's FADT disables PCIe ASPM.
#
#   - `sudo battery-test [seconds]`: on battery, measures the average draw
#     over the window (default 300 s) from the battery's energy counter, plus
#     turbostat package watts and package C-state residency, dGPU / root-port
#     runtime-PM state, devices still pinned at power/control=on and
#     processes holding /dev/nvidia*. Logs to ~/battery-test/<entry>-<date>.log.
#     `battery-test --compare` prints every run's SUMMARY line.
#   - "no-dgpu" boot entry: NVIDIA driver not loaded, and udev removes the
#     GPU's PCI functions so its root port (00:01.0) can power the slot off
#     (D3cold via ACPI _PR3). No CUDA, no offload, no HDMI/DP (those ports are
#     wired to the dGPU) in this entry.
#   - "no-dgpu-aspm" boot entry: no-dgpu plus PCIe ASPM forced on despite
#     the FADT, with L1 substates (powersupersave). The kernel warns this can
#     hang some machines; that is why it is a separate entry.
#
# Procedure: same conditions for every run (unplugged for a minute or two,
# same brightness, same power profile, same apps open, ideally few, lid open,
# Wi-Fi on). Run `sudo battery-test` once on each of: default, nvidia-open,
# no-dgpu, no-dgpu-aspm (hold Space at power-on for the boot menu), then
# `battery-test --compare`. What to look at: PkgWatt and how much of the time
# the package reaches pc8/pc10 (Pk%pc10) are the reliable signal; battery_w
# vs power_now_w differing by >10-15% means the energy counter was too coarse
# for the window, re-run with `sudo battery-test 600`. An entry only counts
# as a win if it is also stable, including a suspend/resume (Quick Settings
# or `systemctl suspend`; the lid is ignored, see system/sleep.nix).
{ config, lib, pkgs, ... }:
let
  # "PCI:1:0:0" (decimal, as nvidia.nix wants it) -> sysfs "0000:01:00.0"
  pciAddr =
    let
      p = map lib.toInt (lib.tail (lib.splitString ":" config.hardware.nvidia.prime.nvidiaBusId));
      hex = w: n: lib.fixedWidthString w "0" (lib.toLower (lib.toHexString n));
    in
    "0000:${hex 2 (lib.elemAt p 0)}:${hex 2 (lib.elemAt p 1)}.${hex 1 (lib.elemAt p 2)}";

  # The CPU's PCIe root port the dGPU hangs off (PEG, 00:01.0 on this board).
  rootPort = "0000:00:01.0";

  # No NVIDIA driver, dGPU removed from the PCI bus so its root port powers
  # the slot off (verified: 00:01.0 reaches D3cold).
  noDgpu = {
    # Without "nvidia" here the whole hardware.nvidia module (driver, PRIME
    # offload, nvidia-drm) is off; GNOME/Hyprland run on i915 as they already
    # do in the default entry.
    services.xserver.videoDrivers = lib.mkForce [ "modesetting" ];
    boot.blacklistedKernelModules = [ "nouveau" "nvidia" "nvidia_drm" "nvidia_modeset" "nvidia_uvm" ];
    # Remove the GPU's PCI functions (HDMI audio 0x0403, VGA/3D 0x03xx) so
    # nothing can wake them and the root port can runtime-suspend and cut
    # power. Same approach as the Arch wiki's "fully power down discrete GPU".
    services.udev.extraRules = ''
      ACTION=="add", SUBSYSTEM=="pci", ATTR{vendor}=="0x10de", ATTR{class}=="0x040300", ATTR{power/control}="auto", ATTR{remove}="1"
      ACTION=="add", SUBSYSTEM=="pci", ATTR{vendor}=="0x10de", ATTR{class}=="0x03[0-9]*", ATTR{power/control}="auto", ATTR{remove}="1"
    '';
  };

  turbostatColumns = "Busy%,PkgWatt,CorWatt,GFXWatt,Pkg%pc2,Pkg%pc3,Pkg%pc6,Pkg%pc8,Pk%pc10";

  batteryTest = pkgs.writeShellApplication {
    name = "battery-test";
    runtimeInputs = [
      pkgs.coreutils pkgs.gawk pkgs.gnugrep pkgs.findutils pkgs.getent
      config.boot.kernelPackages.turbostat
    ];
    text = ''
      user=''${SUDO_USER:-$(id -un)}
      home=$(getent passwd "$user" | cut -d: -f6)
      outdir="$home/battery-test"

      case "''${1:-}" in
        -h|--help)
          echo "usage: sudo battery-test [seconds]   measure on battery (default 300 s), log to $outdir"
          echo "       battery-test --compare         SUMMARY line of every run"
          exit 0 ;;
        --compare)
          for f in "$outdir"/*.log; do
            [ -e "$f" ] || { echo "no runs in $outdir yet"; exit 1; }
            printf '%s\n  ' "$(basename "$f" .log)"
            grep -h '^SUMMARY' "$f" || echo "(no SUMMARY: run did not finish)"
          done
          exit 0 ;;
      esac

      secs=''${1:-300}
      settle=20

      # Which boot entry is running: match /run/current-system against the
      # specialisations of every system generation; the parent has none.
      cur=$(readlink -f /run/current-system)
      entry=default
      for s in /nix/var/nix/profiles/system-*-link/specialisation/*; do
        [ -e "$s" ] || continue
        if [ "$(readlink -f "$s")" = "$cur" ]; then entry=$(basename "$s"); break; fi
      done

      bat=""
      for d in /sys/class/power_supply/*; do
        [ "$(cat "$d/type")" = Battery ] && { bat=$d; break; }
      done
      [ -n "$bat" ] || { echo "no battery found" >&2; exit 1; }
      for d in /sys/class/power_supply/*; do
        if [ "$(cat "$d/type")" = Mains ] && [ "$(cat "$d/online")" = 1 ]; then
          echo "On AC power: battery readings are meaningless. Unplug and re-run." >&2
          exit 1
        fi
      done

      mkdir -p "$outdir"
      log="$outdir/$entry-$(date +%Y%m%d-%H%M%S).log"
      exec > >(tee "$log") 2>&1

      rpm() {  # runtime-PM status of a PCI device, or "absent"
        if [ -e "/sys/bus/pci/devices/$1" ]; then
          cat "/sys/bus/pci/devices/$1/power/runtime_status"
        else
          echo absent
        fi
      }

      echo "battery-test: entry=$entry kernel=$(uname -r) $(date)"
      echo "cmdline: $(cat /proc/cmdline)"
      echo "battery: $(cat "$bat/capacity")%, health $(awk -v f="$(cat "$bat/energy_full")" -v d="$(cat "$bat/energy_full_design")" 'BEGIN{printf "%.0f%%", 100*f/d}')"
      echo "brightness: $(cat /sys/class/backlight/*/brightness | head -1)/$(cat /sys/class/backlight/*/max_brightness | head -1)"
      echo "cpu profile: $(cat /sys/devices/system/cpu/cpu0/cpufreq/energy_performance_preference) no_turbo=$(cat /sys/devices/system/cpu/intel_pstate/no_turbo)"
      echo "aspm policy: $(cat /sys/module/pcie_aspm/parameters/policy)"
      if [ -r /proc/driver/nvidia/gpus/${pciAddr}/power ]; then
        grep -E "Runtime D3 status|Video Memory:" /proc/driver/nvidia/gpus/${pciAddr}/power | sed 's/^/nvidia: /'
      fi
      echo
      echo "PCI devices pinned at power/control=on:"
      pm_on=0
      for d in /sys/bus/pci/devices/*; do
        if [ "$(cat "$d/power/control")" = on ]; then
          pm_on=$((pm_on + 1))
          echo "  $(basename "$d") $(basename "$(readlink "$d/driver" 2>/dev/null || echo none)")"
        fi
      done
      if [ "$(id -u)" -eq 0 ]; then
        echo "processes holding /dev/nvidia* (they keep the dGPU awake):"
        for p in /proc/[0-9]*; do
          if find "$p/fd" -lname '/dev/nvidia*' -print -quit 2>/dev/null | grep -q .; then
            echo "  $(basename "$p") $(tr '\0' ' ' < "$p/cmdline" | cut -c1-80)"
          fi
        done
      fi
      echo

      echo "settling $settle s, then measuring $secs s; do not touch the machine..."
      sleep "$settle"

      ts=$(mktemp)
      tspid=""
      if [ "$(id -u)" -eq 0 ]; then
        turbostat --quiet --Summary --interval "$secs" --num_iterations 1 \
          --show ${turbostatColumns} > "$ts" 2> "$ts.err" &
        tspid=$!
      else
        echo "(not root: no turbostat package figures; run with sudo)"
      fi

      e0=$(cat "$bat/energy_now"); t0=$(date +%s)
      dgpu_samples=""; root_samples=""; pnow_sum=0; n=0
      while [ $(( $(date +%s) - t0 )) -lt "$secs" ]; do
        sleep 10
        dgpu_samples="$dgpu_samples $(rpm ${pciAddr})"
        root_samples="$root_samples $(rpm ${rootPort})"
        pnow_sum=$((pnow_sum + $(cat "$bat/power_now"))); n=$((n + 1))
      done
      e1=$(cat "$bat/energy_now"); t1=$(date +%s)
      if [ -n "$tspid" ]; then
        # Must not abort the run (errexit): the battery figures stand alone.
        wait "$tspid" || { echo "turbostat failed (exit $?):"; cat "$ts.err"; }
      fi

      # energy_now is in uWh; power_now in uW.
      battery_w=$(awk -v a="$e0" -v b="$e1" -v t=$((t1 - t0)) 'BEGIN{printf "%.2f", (a-b)*3600/(t*1e6)}')
      power_now_w=$(awk -v s="$pnow_sum" -v n="$n" 'BEGIN{printf "%.2f", n ? s/n/1e6 : 0}')
      pct() { echo "$1" | tr ' ' '\n' | awk -v w="$2" 'NF{n++; if($1==w)k++} END{printf "%.0f", n ? 100*k/n : 0}'; }
      dgpu_susp=$(pct "$dgpu_samples" suspended)
      dgpu_absent=$(pct "$dgpu_samples" absent)
      root_susp=$(pct "$root_samples" suspended)
      tsum=$(awk 'NR==1{for(i=1;i<=NF;i++)h[i]=$i; next} NR==2{for(i=1;i<=NF;i++)printf "%s=%s ", h[i], $i}' "$ts")
      rm -f "$ts" "$ts.err"

      echo
      echo "battery draw (energy counter): $battery_w W, avg power_now: $power_now_w W"
      echo "dGPU ${pciAddr}: suspended $dgpu_susp% / absent $dgpu_absent% of samples; root port ${rootPort}: suspended $root_susp%"
      [ -n "$tsum" ] && echo "turbostat: $tsum"
      echo
      echo "SUMMARY entry=$entry secs=$((t1 - t0)) battery_w=$battery_w power_now_w=$power_now_w dgpu_suspended_pct=$dgpu_susp dgpu_absent_pct=$dgpu_absent rootport_suspended_pct=$root_susp pm_on=$pm_on $tsum"
      [ "$(id -u)" -eq 0 ] && chown -R "$user:" "$outdir"
      echo "log: $log"
    '';
  };
in
{
  environment.systemPackages = [ batteryTest ];

  # turbostat reads the package energy and C-state counters through
  # /dev/cpu/*/msr; the msr driver is a module and nothing else loads it.
  boot.kernelModules = [ "msr" ];

  specialisation.no-dgpu.configuration = {
    imports = [ noDgpu ];
    system.nixos.tags = [ "no-dgpu" ];
  };

  # On top of no-dgpu: measured 2026-12-04, the dGPU's PCIe link alone kept
  # the package out of PC8 (0% on default, 55% on no-dgpu), so ASPM can only
  # show its effect once the dGPU is gone. Compare against the no-dgpu runs.
  specialisation.no-dgpu-aspm.configuration = {
    imports = [ noDgpu ];
    system.nixos.tags = [ "no-dgpu-aspm" ];
    boot.kernelParams = [ "pcie_aspm=force" "pcie_aspm.policy=powersupersave" ];
  };
}
