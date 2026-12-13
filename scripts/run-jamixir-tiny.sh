#!/usr/bin/env bash
# Isolated tiny network. Set JAMIXIR_HOME for persistent development.
set -euo pipefail
src=$(dirname "$0")/../tools/jam-native/sparse.c
data=/tmp
run=(--rm --name js-jam-tiny --cpus 1.15)
if [[ -n ${JAMIXIR_HOME:-} ]]; then
  [[ $JAMIXIR_HOME = /* && -d $JAMIXIR_HOME/db ]]
  mkdir "$JAMIXIR_HOME/runtime"
  dir=$JAMIXIR_HOME/runtime
  data=/state
  run=(-d --name locus-jam-dev --restart unless-stopped --cpus 2 --stop-timeout 45
       --log-opt max-size=10m --log-opt max-file=3 -v "$JAMIXIR_HOME/db:/state")
else
  dir=$(mktemp -d)
  trap 'rm -rf -- "$dir"' EXIT
fi
extra=()
if [[ ${JAMIXIR_SPARSE_MEMORY:-0} == 1 ]]; then
  gcc -shared -fPIC -O2 "$src" -o "$dir/sparse.so"
  extra+=(-e LD_PRELOAD=/jam/sparse.so)
fi
fetch() {
  if [[ -n ${JAMIXIR_CACHE:-} ]]; then
    cp "$JAMIXIR_CACHE/$2" "$2"
  else
    curl -fLsS --retry 3 "$1" -o "$2"
  fi
}
cd "$dir"
fetch https://github.com/jamixir/jamixir-releases/releases/download/0.8.1/jamixir_linux-x86-64_0.8.1_tiny.tar.gz node.tgz
echo 'cb74c273ac993b4f9edd9dd4c4117fe49e4ada42cf03d48e24c7faaf4e87195d  node.tgz' | sha256sum -c -
tar xzf node.tgz
if [[ -n ${JAMIXIR_HOME:-} ]]; then
  config=releases/0.8.1/sys.config
  grep -q '{storage_persist,false}' "$config"
  sed -i 's/{storage_persist,false}/{storage_persist,true}/' "$config"
fi
# The bundled spec contains a 0.1.29 bootstrap. Generate the 0.2.0 dev spec.
release=nightly-2026-12-12
pkg=polkajam-$release-linux-x86_64
fetch "https://github.com/paritytech/polkajam-releases/releases/download/$release/$pkg.tgz" polka.tgz
echo '36d138234087a4a97844338fb1007f70e62e99f838134d71dacdac1a79ba0653  polka.tgz' | sha256sum -c -
tar xzf polka.tgz "$pkg/polkajam"
"$pkg/polkajam" --chain dev:40000 dump-spec dev.json
python3 -c 'import json;print(json.dumps(json.load(open("dev.json")),sort_keys=True,separators=(",",":")),end="")' >canonical.json
echo 'd57902f02b00cb289baf57ae9ed027cb9b0766bc863c4b09efbf60c9a4443f9d  canonical.json' | sha256sum -c -
# Ubuntu 24.04 x86_64 host. Run the release with glibc 2.43 in the container.
mounts=()
for file in /usr/bin/openssl /etc/ssl/openssl.cnf /usr/lib/x86_64-linux-gnu/{libatomic.so.1,libnuma.so.1,libsnappy.so.1}; do
  test -f "$file" || { echo "Missing $file" >&2; exit 1; }
  mounts+=(--mount "type=bind,src=$file,dst=$file,readonly")
done
docker run "${run[@]}" --network none --memory 1100m -e DATA="$data" \
  -v "$dir:/jam:ro" -w /jam "${mounts[@]}" "${extra[@]}" -e LANG=C.UTF-8 -e ERL_FLAGS="+S 1:1 +A 1" \
  ubuntu@sha256:a8417def3fc37c2d8cf513fe69ef871d415a45a27847779fae461c5047710edd bash -ec '
    p=lib/jamixir-0.8.1/priv
    shutdown() { kill -TERM $(jobs -p) || true; wait; exit 0; }
    trap shutdown TERM INT
    for i in 0 1 2 3 4 5; do
      rpc=
      if [ "$i" = 0 ]; then rpc=--rpc; fi
      opts=(-d "$DATA/db$i")
      if [[ $DATA = /state ]]; then
        # 0.8.1 assigns --db to both SQLite and RocksDB. Use per-node defaults.
        opts=(-l warning)
        # Six BEAM runtimes share two cores. Park idle schedulers instead of spinning.
        export ERL_FLAGS="+S 1:1 +A 1 +SDio 2 +sbwt none +sbwtdcpu none +sbwtdio none"
        rpc="--rpc-port $((19800+i))"
        export HOME="$DATA/db$i"
        mkdir -p "$HOME"
      fi
      ./jamixir run -c dev.json -k "$p/keys/$i.json" \
        "${opts[@]}" -p "$((40000+i))" $rpc 2>&1 &
    done
    wait -n
    exit 1'
