// Full search of the ScorpioUdp v2 stream lifecycle, C++ version of stream_lifecycle_model.py for one QoS value.
// Mirror images of A and B count once. Build: g++ -O2 -o search stream_lifecycle_full_search.cpp
// Usage: ./search <opens per side, 1 or 2> <table bits, 26 needs 1 GB> [noR1] [noR2] [refany: refuse also while the number is not free]
#include <cstdio>
#include <cstdlib>
#include <cstdint>
#include <vector>
#include <cstring>
#include <algorithm>
using namespace std; typedef uint64_t u64; typedef unsigned __int128 K;
enum{FREE,OPENING,OPEN}; enum{F_OPEN,F_REFUSE,F_RESET,F_FIN0,F_FIN1,F_DONE,F_DATA,NK};
int E=2; bool noR2=false,noR1=false,refany=false;
struct S{uint8_t my,pn,st,me,pe,cl,fa,data,pf,got,slot,dl,dn,pd,later; uint8_t f[2][NK];}; // me/pe/pf/slot: 3=None
struct Bad{const char*m;};
static u64 enc(const S&s){u64 r=0;auto p=[&](int v,int b){r=(r<<b)|v;};p(s.my,2);p(s.pn,2);p(s.st,2);p(s.me,2);p(s.pe,2);p(s.cl,1);p(s.fa,1);p(s.data,1);p(s.pf,2);p(s.got,1);p(s.slot,2);p(s.dl,2);p(s.dn,1);p(s.pd,1);p(s.later,2);for(int e=0;e<2;e++)for(int k=0;k<NK;k++)p(s.f[e][k],2);return r+1;}
static S dec(u64 r){r--;S s;auto g=[&](int b){int v=r&((1<<b)-1);r>>=b;return (uint8_t)v;};for(int e=1;e>=0;e--)for(int k=NK-1;k>=0;k--)s.f[e][k]=g(2);s.later=g(2);s.pd=g(1);s.dn=g(1);s.dl=g(2);s.slot=g(2);s.got=g(1);s.pf=g(2);s.data=g(1);s.fa=g(1);s.cl=g(1);s.pe=g(2);s.me=g(2);s.st=g(2);s.pn=g(2);s.my=g(2);return s;}
static void idle(S&s){s.st=FREE;s.me=s.pe=3;s.cl=s.fa=s.data=0;s.pf=3;s.got=s.dn=s.pd=0;}
static void snd(S&s,int k,int e){if(s.f[e][k]){printf("dup send k%d e%d\n",k,e);exit(2);}s.f[e][k]=1;}
static bool unempty(const S&s){if(s.later)return false;for(int e=0;e<2;e++)for(int k=0;k<NK;k++)if(s.f[e][k]==1||s.f[e][k]==2)return false;return true;}
static bool isfree(const S&s){return s.st==FREE&&(noR1||unempty(s));}
static bool oack(const S&s){return s.me==3||s.f[s.me][F_OPEN]==3;}
static void reset_own(S&s){int e=s.me;bool w=!oack(s);idle(s);if(w)s.later|=1<<e;else snd(s,F_RESET,e);}
static void progress(S&s,const S&peer){
 again: if(s.st==OPEN&&s.cl&&!s.fa&&(oack(s)||noR2)){s.fa=1;snd(s,s.data?F_FIN1:F_FIN0,s.me);}
 if(s.st==OPEN&&s.pf!=3&&s.got==s.pf&&!s.cl){s.cl=1;goto again;}
 if(s.st==OPEN&&s.pf!=3&&s.got==s.pf&&!s.dn){s.dn=1;snd(s,F_DONE,s.pe);}
 if(s.st==OPEN&&s.fa&&s.dn&&s.pd){if(s.data&&!(peer.dl>>s.me&1))throw Bad{"S3"};idle(s);}}
static void recv(S&s,int k,int e){switch(k){
 case F_OPEN: if(e<s.pn)return; if(e>s.pn)throw Bad{"S1 skipped"}; s.pn++;
  if(s.st==OPENING){s.pe=e;s.st=OPEN;}else{if(s.st==OPEN&&s.pf==3)throw Bad{"S2 live"};if(s.slot!=3)throw Bad{"S2 two wait"};s.slot=e;}break;
 case F_REFUSE: if(s.st==OPENING&&s.me==e)idle(s);break;
 case F_RESET: if(e>=s.pn)throw Bad{"S1 RESET overtook"};if(s.slot==e){s.slot=3;return;}if(s.st==OPEN&&s.pe==e)reset_own(s);break;
 case F_FIN0:case F_FIN1: if(s.st==OPEN&&s.pe==e)s.pf=k-F_FIN0;break;
 case F_DONE: if(s.st==OPEN&&s.me==e)s.pd=1;break;
 case F_DATA: if(s.st==OPEN&&s.pe==e&&!s.got){if(s.dl>>e&1)throw Bad{"S4"};s.got=1;s.dl|=1<<e;}break;}}
static void deliver(S&from,S&to,int k,int e){recv(to,k,e);progress(to,from);if(from.f[e][k]==1)from.f[e][k]=2;}
static void ack(S&s,S&peer,int k,int e){s.f[e][k]=3;if(k==F_OPEN&&(s.later>>e&1)){s.later&=~(1<<e);snd(s,F_RESET,e);}progress(s,peer);}
static void settle(S a,S b){S*p[2]={&a,&b};bool ch=true;int n=0;while(ch){ch=false;if(++n>200)throw Bad{"S5 no settle"};
  for(int i=0;i<2;i++){for(int e=0;e<2;e++)for(int k=0;k<NK;k++)if(p[i]->f[e][k]==1){deliver(*p[i],*p[1-i],k,e);ch=true;}
   for(int e=0;e<2;e++)for(int k=0;k<NK;k++)if(p[i]->f[e][k]==2){ack(*p[i],*p[1-i],k,e);ch=true;}}}
 if(!unempty(a)||!unempty(b))throw Bad{"S5 never acked"};
 for(int i=0;i<2;i++){S&x=*p[i],&y=*p[1-i];if(x.st==OPEN&&!(y.st==OPEN&&y.pe==x.me&&x.pe==y.me))throw Bad{"S5 half open"};
  if(x.st==OPENING&&!(y.slot==x.me))throw Bad{"S5 opening unknown"};if(x.st==OPEN&&x.cl)throw Bad{"S7 closed stream hangs"};}}
static vector<K> tab;static u64 mask,cnt;
static bool ins(K k){u64 h=(u64)k*0x9E3779B97F4A7C15ull^(u64)(k>>64)*0xC2B2AE3D27D4EB4Full;h^=h>>29;h*=0xBF58476D1CE4E5B9ull;h^=h>>32;for(u64 i=h&mask;;i=(i+1)&mask){if(tab[i]==k)return false;if(!tab[i]){tab[i]=k;cnt++;return true;}}}
int main(int c,char**v){E=atoi(v[1]);int bits=atoi(v[2]);for(int i=3;i<c;i++){if(!strcmp(v[i],"noR2"))noR2=1;if(!strcmp(v[i],"noR1"))noR1=1;if(!strcmp(v[i],"refany"))refany=1;}
 tab.assign(1ull<<bits,0);mask=(1ull<<bits)-1;S i;memset(&i,0,sizeof i);idle(i);i.slot=3;vector<K> st;
 auto push=[&](const S&a,const S&b){u64 x=enc(a),y=enc(b);if(x>y)swap(x,y);K k=((K)x<<64)|y;if(ins(k))st.push_back(k);};
 push(i,i);u64 tr=0;S a,b;
 try{while(!st.empty()){K k=st.back();st.pop_back();S s[2]={dec((u64)(k>>64)),dec((u64)k)};
  if(cnt>(mask>>4)*14){printf("table full at %lu states, stack %zu: INCOMPLETE, no violation so far\n",cnt,st.size());return 0;}
  settle(s[0],s[1]);
  for(int q=0;q<2;q++){S&m=s[q],&o=s[1-q];auto go=[&](auto fn){S d=m;fn(d);progress(d,o);push(d,o);tr++;};
   if(isfree(m)&&m.my<E){if(m.slot==3)go([](S&d){d.st=OPENING;d.me=d.my++;snd(d,F_OPEN,d.me);});else go([](S&d){d.st=OPEN;d.me=d.my++;d.pe=d.slot;d.slot=3;snd(d,F_OPEN,d.me);});}
   if(m.slot!=3&&(isfree(m)||refany))go([](S&d){int e=d.slot;d.slot=3;snd(d,F_REFUSE,e);});
   if(m.st!=FREE)go([](S&d){reset_own(d);});
   if(m.st==OPEN&&!m.cl){go([](S&d){d.cl=1;});if(!m.data&&(oack(m)||noR2))go([](S&d){d.data=1;snd(d,F_DATA,d.me);});}
   for(int e=0;e<2;e++)for(int kk=0;kk<NK;kk++)if(m.f[e][kk]){a=m;b=o;deliver(a,b,kk,e);push(a,b);tr++;if(m.f[e][kk]==2){a=m;b=o;ack(a,b,kk,e);push(a,b);tr++;}}}}
 }catch(Bad&x){printf("VIOLATION %s after %lu states\n",x.m,cnt);return 1;}
 printf("OK complete: %lu states (A/B symmetric counted once), %lu transitions, E=%d\n",cnt,tr,E);}
