/* phyforce BAR0 NSAMP VAL0 [VAL1 VAL2]: while phydebug shows TXF, keep writing TXE0_PHYCTL/1/2 (0x50c/0x514/0x516)
 * and histogram the phydebug values seen. VAL "-" leaves a register alone. */
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
int main(int c, char **v){
 int fd=open("/dev/mem",O_RDWR); volatile uint8_t *b=mmap(0,0x1000,PROT_READ|PROT_WRITE,MAP_SHARED,fd,strtoull(v[1],0,0));
 unsigned long n=strtoul(v[2],0,0), i, txf=0; long val[3]={-1,-1,-1}; uint32_t seen[32]; unsigned cnt[32], ns=0, k;
 for(k=0;k<3&&3+k<(unsigned)c;k++) if(strcmp(v[3+k],"-")) val[k]=strtol(v[3+k],0,0);
 for(i=0;i<n;i++){ uint32_t d=*(volatile uint32_t*)(b+0x158);
  if(d&4){ txf++; if(val[0]>=0)*(volatile uint16_t*)(b+0x50c)=val[0]; if(val[1]>=0)*(volatile uint16_t*)(b+0x514)=val[1]; if(val[2]>=0)*(volatile uint16_t*)(b+0x516)=val[2];
   d=*(volatile uint32_t*)(b+0x158);
   for(k=0;k<ns&&seen[k]!=d;k++); if(k==ns&&ns<32)seen[ns++]=d; if(k<ns)cnt[k]++; } }
 printf("txf %lu of %lu; phydebug values seen during TXF:",txf,n); for(k=0;k<ns;k++)printf(" %x*%u",seen[k],cnt[k]); printf("\n"); return 0;}
