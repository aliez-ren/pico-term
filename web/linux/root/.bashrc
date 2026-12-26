PS1='\[\e[1;32m\]\u@\h\[\e[0m\]:\[\e[1;34m\]\w\[\e[0m\]\$ '
alias ls='ls --color=auto' ll='ls -l' vi=vim
alias help=/bin/help
# What this terminal starts with. Not from here, where it would be no job of its own.
[ "$START" ] && PROMPT_COMMAND="unset PROMPT_COMMAND; $START"
unset START
