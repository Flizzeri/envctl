# T5: put the logging stand-ins first in claude's PATH. Sourced first thing from
# /home/claude/.bashrc. Being in /etc/profile.d, login shells of other users read it
# too, so it acts only for uid 1001 (claude); UID is set by bash, which claude uses.
case ${UID-} in
  1001)
    case $PATH in
      /opt/envctl-t5/shims:*) ;;
      *) PATH=/opt/envctl-t5/shims:$PATH; export PATH ;;
    esac
    ;;
esac
