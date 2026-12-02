# Install the terminal link and the shell hooks. Exit 77 when elevation is needed.
set -eu
bin=/usr/local/bin
link=$bin/podbag
share=${bin%/bin}/share
if [ -e "$link" ]; then
  [ -L "$link" ] && [ "$(readlink "$link")" = "$1" ] || {
    echo "$link already exists" >&2
    exit 1
  }
fi

# Keep existing completion files. Each hook loads the running CLI's rules.
hook() {
  file=$share/$1
  [ ! -e "$file" ] && [ ! -L "$file" ] || return 0
  mkdir -p "${file%/*}" || exit 77
  stage=$(mktemp "${file%/*}/.podbag.XXXXXXXX") || exit 77
  trap 'rm -f "$stage"' EXIT
  cat > "$stage"
  chmod 644 "$stage"
  ln "$stage" "$file" || [ -f "$file" ] || exit 77
  rm -f "$stage"
  trap - EXIT
}
hook zsh/site-functions/_podbag <<'ZSH'
#compdef podbag
source <(command podbag completions zsh) || return
_podbag "$@"
ZSH
hook bash-completion/completions/podbag <<'BASH'
source <(command podbag completions bash)
BASH
hook fish/vendor_completions.d/podbag.fish <<'FISH'
command podbag completions fish | source
FISH

mkdir -p "$bin" || exit 77
if [ -L "$link" ] && [ ! -e "$link" ]; then rm -f "$link" || exit 77; fi
[ -e "$link" ] || ln -s "$1" "$link" || exit 77
