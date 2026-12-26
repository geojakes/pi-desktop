#!/usr/bin/env python3
import fcntl, json, os, shlex, sys, time
here = os.path.dirname(os.path.abspath(__file__))
args = sys.argv[1:]
with open(here + "/security.log", "a") as log: log.write(json.dumps(args) + "\n")
if os.path.exists(here + "/locked"): sys.exit(36)
# The user is asked to unlock it, and does not answer.
if os.path.exists(here + "/asks"): time.sleep(600)
def used(account):
    files = [here + "/agent/auth.json", here + "/agent/mcp.json"]
    return any(os.path.exists(f) and account in open(f).read() for f in files)
store = here + "/keychain.json"
# Like the real one, it does one thing at a time: pi-host may delete a key while
# Pi reads another. The end of the program unlocks it.
lock = open(here + "/keychain.lock", "w")
fcntl.flock(lock, fcntl.LOCK_EX)
items = json.load(open(store)) if os.path.exists(store) else {}
def run(args):
    options = dict(zip(args[1::2], args[2::2]))
    item = options.get("-s", "") + "/" + options.get("-a", "")
    if args[0] == "add-generic-password":
        if os.path.exists(here + "/slow"): time.sleep(2)
        items[item] = bytes.fromhex(options["-X"]).decode()
    elif item not in items: return 44
    elif args[0] == "delete-generic-password":
        if used(options["-a"]): open(here + "/deleted-in-use", "w").close()
        del items[item]
    elif args[0] == "find-generic-password" and args[-1] == "-w":
        print(items[item])
        return 0
    else: return 2
    # In one step, because the tests read it too. They pass over files of this name
    # when they look for keys that got out.
    os.makedirs(here + "/new", exist_ok=True)
    with open(here + "/new/keychain.json", "w") as f: json.dump(items, f)
    os.replace(here + "/new/keychain.json", store)
    return 0
if args == ["-i"]:
    for line in sys.stdin: run(shlex.split(line))
    sys.exit(0)
sys.exit(run(args))
