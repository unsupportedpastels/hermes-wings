# Ends a script when the app that started it is gone. Bash 3.2 and newer.
#
# Its input is the app: first the script's number and mark, then a line for each process that left
# the script's group: number and start time, or the number alone once it is over. The input ends
# when the app does, however that happens.
read -r pid mark || exit
seen=()
while read -r found started; do
  case $started in
    '') unset "seen[found]" ;;
    *) seen[found]=$started ;;
  esac
done

# Every process: number, parent, group (Linux: session) and start time.
rows() {
  if [ -d /proc/self ]; then
    for stat in /proc/[0-9]*/stat; do
      line=
      read -r -d '' line <"$stat"
      # The name before the last bracket can hold anything.
      set -- ${line##*) }
      [ $# -ge 20 ] && echo "${stat//[^0-9]/} $2 $4 ${20}"
    done
  else
    ps -axo pid=,ppid=,pgid=,lstart=
  fi
}

# macOS prints a start time as a date. `date` writes the same one, in the same language and zone.
if [ ! -d /proc/self ]; then
  for found in "${!seen[@]}"; do
    set -- $(date -r "${seen[found]}" +%c)
    seen[found]=$*
  done
fi

for _ in 1 2 3 4 5; do
  # All of one look, before anything is killed: afterwards a child no longer names its parent.
  rows | {
    parent=() mine=()
    while read -r found above group started; do
      parent[found]=$above
      set -- $started
      if [ "$group" = "$pid" ] || { [ $# -gt 0 ] && [ "$*" = "${seen[found]}" ]; }; then
        mine[found]=1
      fi
    done
    more=1
    while [ "$more" ]; do
      more=
      for found in "${!parent[@]}"; do
        if [ -z "${mine[found]}" ] && [ "${mine[${parent[found]}]}" ]; then
          mine[found]=1 more=1
        fi
      done
    done
    unset "mine[0]" "mine[1]" "mine[$$]"
    [ "${#mine[@]}" = 0 ] || kill -KILL "${!mine[@]}"
  }
  kill -KILL -- "-$pid"
  if [ -d /proc/self ]; then
    for env in /proc/[0-9]*/environ; do
      grep -qzxF -- "$mark" "$env" || continue
      env=${env#/proc/}
      kill -KILL "${env%/environ}"
    done
  else
    ps -Eaxww -o pid=,command= | while read -r found rest; do
      case " $rest " in *" $mark "*) kill -KILL "$found" ;; esac
    done
  fi
done
