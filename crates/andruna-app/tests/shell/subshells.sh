# What the shell runs in a child (ADR 0226, amendment), run by
# tests/child_process.rs in a working directory of its own: pipelines,
# subshells, command substitution and background jobs, and that they have the
# state of the shell that started them. Each case compares a result with what
# a shell that forks gives; the last line says how many were right.
t() { # name expected actual
  if [ "$2" = "$3" ]; then ok=$((ok+1)); else echo "FAIL $1: want [$2] got [$3]"; fi
}
ok=0
dir=$PWD
t ext3 "b" "$(printf 'a\nb\nc\n' | grep -v a | head -n 1)"
t sort "1 2 3 " "$(printf '3\n1\n2\n' | sort | tr '\n' ' ')"
t nested "a(b(c))" "$(echo "a($(echo "b($(echo c))"))")"
t back "x y" "`echo x \`echo y\``"
v=1; (v=2; cd /; echo $v $PWD > "$dir/o1"); t sub "2 /|1 $dir" "$(cat o1)|$v $PWD"
(exit 7); t status 7 $?
true | (exit 5); t pstat 5 $?
(exit 3) | true; t pstat2 "3 0" "${PIPESTATUS[*]}"
set -o pipefail; (exit 3) | true; t pipefail 3 $?; set +o pipefail
f() { local a=loc; typeset -i n=5; g=glob; (n=n+1; echo "$a $n $g $1 $#"; a=in; h "$a"); echo "$a"; }
h() { echo "h:$1:$a"; }
t func "loc 6 glob p1 2|h:in:in|loc|" "$(f p1 'p 2' | tr '\n' '|')"
set -A arr one 'two  sp' three; arr[7]=x
t arr "4 two  sp x 0 1 2 7" "$(echo "${#arr[*]} ${arr[1]} ${arr[7]} ${!arr[*]}")"
sp=' q"uo'\''te $x `y` \ * 
new	tab '; t special "$sp" "$(echo "$sp")"
t heredoc "line 1
  two \$v" "$(cat <<EOF
line $v
  two \$v
EOF
)"
t heredoc2 'A$v|B' "$( (cat <<'X'; cat <<-Y) | tr '\n' '|' | sed 's/|$//'
A$v
X
	B
	Y
)"
p=$$; t pid $p "$(echo $$)"
t pid2 $p "$(sh -c "echo $$")"
t bashpid yes "$( [ $BASHPID != $$ ] && echo yes)"
t ppid "$PPID" "$(echo $PPID)"
set -- a 'b c' ''; t pos "3<a><b c><>" "$(echo "$#$(printf '<%s>' "$@")")"
shift; t shift "2 b c" "$(echo "$# $1")"
sleep 0.1 & pid=$!; wait $pid; t wait 0 $?
(exit 4) & wait $!; t wait4 4 $?
sh -c 'exit 6' & wait $!; t wait6 6 $?
sleep 30 & k=$!; kill $k; wait $k; t kill 143 $?
(sleep 30) & k=$!; kill $k; wait $k; t kill2 143 $?
big=$(head -c 200000 /dev/zero | tr '\0' x); t big 200000 ${#big}
t bigstate 200000 "$(echo ${#big})"
t bigpipe 200001 "$(echo "$big" | cat | wc -c)"
t dollarq "9" "$( (exit 9); echo $?)"
false; t q1 1 "$(echo $?)"
typeset -i16 hex=255; t int "16#ff" "$(echo $hex)"
typeset -u up=abc; t upper ABC "$(echo $up)"
typeset -ix ei=5; t envint 5 "$(printenv ei)"; ei=ei+1; t envint2 6 $ei
t envsub 6 "$(printenv ei)"
typeset -n ref=v; t ref 1 "$(echo $ref)"
alias ll='echo aliased'; t alias aliased "$(eval ll)"
IFS=:; z=a:b; t ifs "a b" "$(echo $z)"; unset IFS
set -f; t opt '*' "$(echo *)"; set +f
set -e; t errexit "" "$(false; echo no)"; set +e
trap 'echo bye' EXIT; t trapexit "x" "$(echo x)"; trap - EXIT
t trapsub "x
subbye" "$(trap 'echo subbye' EXIT; echo x)"
trap '' USR1; t ign "trap -- '' USR1" "$(trap)"; trap - USR1
case x in x) t case y "$(case a in (a) echo y;; esac)";; esac
t loop "1 2 3 " "$(for i in 1 2 3; do echo -n "$i "; done)"
t brk "1" "$(for i in 1 2 3; do echo $i; break; done)"
i=0; while (( i < 3 )); do (break); i=$((i+1)); done; t subbreak 3 $i
t whileread "3" "$(printf 'a\nb\nc\n' | { c=0; while read l; do c=$((c+1)); done; echo $c; })"
{ echo 1; (echo 2; (echo 3); echo 4); sh -c 'echo 5'; echo 6; } > o2; t share "1 2 3 4 5 6 " "$(tr '\n' ' ' < o2)"
{ read a; (read b; echo "$b" > o3); read c; } < o2; t shareread "1 2 3" "$a $(cat o3) $c"
exec 5>o4; (echo five >&5); echo six >&5; exec 5>&-; t fd5 "five six" "$(echo $(cat o4))"
umask 027; t umask 027 "$(umask)"
t subst 'hi "q"' "$(echo ${nope:-hi "\"q\""})"
t arith 7 "$(echo $((3+4)))"
t dbr yes "$([[ abc = a* && -d / ]] && echo yes)"
t fndef "in" "$(k() { echo in; }; k)"
t notfound 127 "$(nosuchprog 2>/dev/null; echo $?)"
nosuchprog 2>/dev/null | cat; t nf2 "127 0" "${PIPESTATUS[*]}"
ls /nosuch > /nosuchdir/x 2>/dev/null | cat; t redirfail "1 0" "${PIPESTATUS[*]}"
yes | head -n 1 > o5; t yes y "$(cat o5)"
echo 'print "$0 $1"' > s.sh; t script "./s.sh A" "$(sh ./s.sh A)"
t dollar0 "$0" "$(echo $0)"
(echo $LINENO) > ln; t lineno "$LINENO" "$(cat ln)"
mkdir -p d; t cd "$dir/d" "$(cd d; pwd)"
cat |&
print -p to; read -p x; t coproc to "$x"; exec 3>&p; exec 3>&-; wait
t uns "[]" "$(unset v; echo "[$v]")"
t return "a" "$(rr() { echo a; return 3; echo b; }; rr)"
r2() { (return 4); echo $?; }; t subret 4 "$(r2)"
eval 't ev x "$(echo x)"'
t readp "a b" "$(echo "a b" | while read x y; do echo "$x $y"; done)"
x=$(exit 12); t csstat 12 $?
t tilde "$HOME" "$(echo ~)"
t sec ok "$( [ $SECONDS -ge 0 ] && echo ok)"
t rand yes "$(a=$RANDOM; b=$(echo $RANDOM); [ $a != $b ] && echo yes)"
PATH=/system/bin:/x; t path "/system/bin:/x" "$(echo $PATH)"
# The shell that starts a pipeline in the background ends before it does.
PATH=/system/bin
sh -c '(sleep 0.5; echo late) > late &'; sleep 2; t outlive late "$(cat late)"
sh -c 'echo x | (sleep 0.5; cat > late2) &'; sleep 2; t outlive2 x "$(cat late2)"
sh -c '{ sleep 0.5; echo y; } | cat > late3 &'; sleep 2; t outlive3 y "$(cat late3)"
# The state of a shell that ends at once reaches its subshell.
sh -c 'v=$(head -c 300000 /dev/zero | tr "\0" z); (sleep 0.2; echo ${#v} > late4) &'
sleep 2; t outlive4 300000 "$(cat late4)"
t bgpipe "a
0" "$( (echo a | cat) & wait $!; echo $?)"
echo "ok=$ok"
