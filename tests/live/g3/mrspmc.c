/* sysctl hw.mrspmc.{mmcr0,mmcr1}: the 750's performance counters. Programs read UPMC1-4 themselves. */
#include <sys/cdefs.h>
#include <sys/param.h>
#include <sys/module.h>
#include <sys/sysctl.h>
#include <sys/callout.h>
#include <sys/cpu.h>
#include <sys/intr.h>
#include <sys/proc.h>
#include <sys/lwp.h>
#include <sys/systm.h>
#include <machine/frame.h>
MODULE(MODULE_CLASS_MISC, mrspmc, NULL);
static struct sysctllog *lg;
static int m0, m1;
/* hw.mrspmc.pid = N: from then on 333 times a second where process N is; hw.mrspmc.pcs: what was seen.
 * 1: it is not running. hw.mrspmc.lrs: the link register then, who called a function that calls none. */
#define NPC 12000
static uint32_t pcs[NPC], lrs[NPC]; static int npc, pid, lid;	/* lid: only this thread, 0 any */ static callout_t co;
static void look(void *a) {
	uint32_t w = 5, r = 0;	/* the lock is taken: not seen */
	if (mutex_tryenter(&proc_lock)) {
		struct proc *p = proc_find_raw(pid); struct lwp *l; w = 1;
		if (p != NULL && p->p_stat == SACTIVE) LIST_FOREACH(l, &p->p_lwps, l_sibling)
			if ((lid == 0 || l->l_lid == lid) && (l->l_stat == LSONPROC || l->l_stat == LSRUN)) w = l->l_md.md_utf->tf_srr0 & ~3u, r = l->l_md.md_utf->tf_lr;
		mutex_exit(&proc_lock);
	}
	if (npc < NPC) { lrs[npc] = r; pcs[npc++] = w; }
	if (npc < NPC && pid) callout_schedule(&co, 3);
}
/* hw.mrspmc.colors = N: hand out pages in an order that spreads them over the L2 cache */
#include <uvm/uvm_extern.h>
void uvm_page_recolor(int);
static int colors;
static int recolor(SYSCTLFN_ARGS) {
	struct sysctlnode n = *rnode; int v = uvmexp.ncolors; n.sysctl_data = &v;
	int e = sysctl_lookup(SYSCTLFN_CALL(&n)); if (e || newp == NULL) return e;
	if (v < 1 || v > 128 || (v & (v - 1))) return EINVAL;
	uvm_page_recolor(v); return 0;
}
/* hw.mrspmc.mark = N: process N alone gets the "marked" bit, for MMCR0 0x08000000 */
static int marked;
static int mark(SYSCTLFN_ARGS) {
	struct sysctlnode n = *rnode; int v = marked; n.sysctl_data = &v; struct lwp *t; struct proc *p;
	int e = sysctl_lookup(SYSCTLFN_CALL(&n)); if (e || newp == NULL) return e;
	mutex_enter(&proc_lock);
	if ((p = proc_find_raw(v)) != NULL && p->p_stat == SACTIVE) { marked = v; LIST_FOREACH(t, &p->p_lwps, l_sibling) t->l_md.md_utf->tf_srr1 |= 4; } else e = ESRCH;
	mutex_exit(&proc_lock); return e;
}
/* hw.mrspmc.nom = VA: this page of the calling program is no longer "memory coherent" (its page table entry's M bit), until
 * the entry is made again. nomn: how many were. */
#include <uvm/uvm_extern.h>
#include <powerpc/oea/pte.h>
static int nomn;
static int nom(SYSCTLFN_ARGS) {
	struct sysctlnode n = *rnode; int v = 0; n.sysctl_data = &v;
	int e = sysctl_lookup(SYSCTLFN_CALL(&n)); if (e || newp == NULL) return e;
	vaddr_t va = (uint32_t)v & ~0xfffu; const register_t *sr = (void *)vm_map_pmap(&curproc->p_vmspace->vm_map); /* pm_sr, struct pmap's first */ uint32_t sdr, msr;
	uint32_t vsid = sr[va >> 28] & 0xffffff;
	__asm volatile("mfspr %0,25" : "=r"(sdr));
	uint32_t mask = ((sdr & 0x1ff) << 10) | 0x3ff, h = (vsid ^ ((va & ADDR_PIDX) >> ADDR_PIDX_SHFT)) & mask, base = sdr & 0xffff0000;
	uint32_t want = PTE_VALID | (vsid & 0xffffff) << 7 | ((va >> 22) & 0x3f); e = ENOENT;
	__asm volatile("mfmsr %0" : "=r"(msr)); __asm volatile("mtmsr %0; isync" :: "r"(msr & ~0x8000u));
	for (int k = 0; k < 2; k++, h ^= mask) for (int i = 0; i < 8; i++) {
		volatile uint32_t *t = (volatile uint32_t *)(base + h * 64 + i * 8);
		if (t[0] != (want | (k ? PTE_HID : 0)) || !(t[1] & PTE_M)) continue;
		t[0] &= ~PTE_VALID; __asm volatile("sync; tlbie %0; eieio; sync" :: "r"(va));
		t[1] &= ~PTE_M; __asm volatile("eieio"); t[0] |= PTE_VALID; __asm volatile("sync"); nomn++; e = 0;
	}
	__asm volatile("mtmsr %0; isync" :: "r"(msr)); return e;
}
/* hw.mrspmc.nomp = PID: the same for all pages of that process that have an entry now; -PID: coherent again. Segments 12
 * and 13 are the kernel's. */
static int nomp(SYSCTLFN_ARGS) {
	struct sysctlnode n = *rnode; int v = 0, e; n.sysctl_data = &v; uint32_t sr[16], sdr, msr; struct proc *p;
	if ((e = sysctl_lookup(SYSCTLFN_CALL(&n))) || newp == NULL) return e;
	mutex_enter(&proc_lock); e = ESRCH;
	if ((p = proc_find_raw(v < 0 ? -v : v)) != NULL && p->p_stat == SACTIVE) { memcpy(sr, vm_map_pmap(&p->p_vmspace->vm_map), sizeof(sr)); e = 0; }
	mutex_exit(&proc_lock); if (e) return e;
	__asm volatile("mfspr %0,25" : "=r"(sdr)); __asm volatile("mfmsr %0" : "=r"(msr));
	volatile uint32_t *t = (volatile uint32_t *)(sdr & 0xffff0000), *end = t + (((sdr & 0x1ff) << 10 | 0x3ff) + 1) * 16; nomn = 0;
	for (; t < end; t += 2) {
		uint32_t hi = t[0], id = hi >> 7 & 0xffffff; int k;
		if (!(hi & PTE_VALID) || !(t[1] & PTE_M) == (v > 0)) continue;
		for (k = 0; k < 16 && (sr[k] & 0xffffff) != id; k++) ;
		if (k == 16 || k == 13 || k == 12) continue;
		__asm volatile("mtmsr %0; isync" :: "r"(msr & ~0x8000u));
		if (t[0] == hi) {
			t[0] = hi & ~PTE_VALID; __asm volatile("sync"); for (int a = 0; a < 64; a++) __asm volatile("tlbie %0" :: "r"(a << 12)); __asm volatile("eieio; sync");
			if (v > 0) t[1] &= ~PTE_M; else t[1] |= PTE_M;
			__asm volatile("eieio"); t[0] = hi; __asm volatile("sync"); nomn++;
		}
		__asm volatile("mtmsr %0; isync" :: "r"(msr));
	}
	return 0;
}
static int start(SYSCTLFN_ARGS) {
	struct sysctlnode n = *rnode; int v = pid; n.sysctl_data = &v;
	int e = sysctl_lookup(SYSCTLFN_CALL(&n)); if (e || newp == NULL) return e;
	callout_halt(&co, NULL); npc = 0; pid = v; if (pid) callout_reset(&co, 1, look, NULL); return 0;
}
static void set(void) {
	__asm volatile("mtspr 952,%0; mtspr 953,%1; mtspr 954,%1; mtspr 957,%1; mtspr 958,%1; mtspr 956,%2; isync; mtspr 952,%3; isync"
	    :: "r"(0x80000000), "r"(0), "r"(m1), "r"(m0));
}
static int hand(SYSCTLFN_ARGS) {
	struct sysctlnode n = *rnode; int v = *(int *)rnode->sysctl_data; n.sysctl_data = &v;
	int e = sysctl_lookup(SYSCTLFN_CALL(&n)); if (e || newp == NULL) return e;
	*(int *)rnode->sysctl_data = v & ~0x0400c000; set(); return 0;	/* never the interrupt */
}
static int mrspmc_modcmd(modcmd_t cmd, void *a) {
	const struct sysctlnode *r = NULL;
	switch (cmd) {
	case MODULE_CMD_INIT:
		sysctl_createv(&lg, 0, NULL, &r, 0, CTLTYPE_NODE, "mrspmc", NULL, NULL, 0, NULL, 0, CTL_HW, CTL_CREATE, CTL_EOL);
		if (r == NULL) return EINVAL;
		sysctl_createv(&lg, 0, &r, NULL, CTLFLAG_READWRITE, CTLTYPE_INT, "mmcr0", NULL, hand, 0, &m0, 0, CTL_CREATE, CTL_EOL);
		sysctl_createv(&lg, 0, &r, NULL, CTLFLAG_READWRITE, CTLTYPE_INT, "mmcr1", NULL, hand, 0, &m1, 0, CTL_CREATE, CTL_EOL);
		callout_init(&co, 0);
		sysctl_createv(&lg, 0, &r, NULL, CTLFLAG_READWRITE, CTLTYPE_INT, "lid", NULL, NULL, 0, &lid, 0, CTL_CREATE, CTL_EOL);
		sysctl_createv(&lg, 0, &r, NULL, CTLFLAG_READWRITE, CTLTYPE_INT, "pid", NULL, start, 0, &pid, 0, CTL_CREATE, CTL_EOL);
		sysctl_createv(&lg, 0, &r, NULL, CTLFLAG_READONLY, CTLTYPE_INT, "npc", NULL, NULL, 0, &npc, 0, CTL_CREATE, CTL_EOL);
		sysctl_createv(&lg, 0, &r, NULL, CTLFLAG_READONLY, CTLTYPE_STRUCT, "pcs", NULL, NULL, 0, pcs, sizeof(pcs), CTL_CREATE, CTL_EOL);
		sysctl_createv(&lg, 0, &r, NULL, CTLFLAG_READONLY, CTLTYPE_STRUCT, "lrs", NULL, NULL, 0, lrs, sizeof(lrs), CTL_CREATE, CTL_EOL);
		sysctl_createv(&lg, 0, &r, NULL, CTLFLAG_READWRITE, CTLTYPE_INT, "mark", NULL, mark, 0, &marked, 0, CTL_CREATE, CTL_EOL);
		sysctl_createv(&lg, 0, &r, NULL, CTLFLAG_READWRITE, CTLTYPE_INT, "colors", NULL, recolor, 0, &colors, 0, CTL_CREATE, CTL_EOL);
		sysctl_createv(&lg, 0, &r, NULL, CTLFLAG_READWRITE, CTLTYPE_INT, "nom", NULL, nom, 0, NULL, 0, CTL_CREATE, CTL_EOL);
		sysctl_createv(&lg, 0, &r, NULL, CTLFLAG_READWRITE, CTLTYPE_INT, "nomp", NULL, nomp, 0, NULL, 0, CTL_CREATE, CTL_EOL);
		sysctl_createv(&lg, 0, &r, NULL, CTLFLAG_READONLY, CTLTYPE_INT, "nomn", NULL, NULL, 0, &nomn, 0, CTL_CREATE, CTL_EOL);
		return 0;
	case MODULE_CMD_FINI: m0 = m1 = 0; set(); sysctl_teardown(&lg); pid = 0; callout_halt(&co, NULL); callout_destroy(&co); return 0;
	default: return ENOTTY;
	}
}
