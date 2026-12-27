// SPDX-License-Identifier: GPL-2.0-or-later
/*
 * Broadcom B43 wireless driver
 * IEEE 802.11ac AC-PHY: PHY tables and the file that holds the large ones
 */

#include "b43.h"
#include "phy_ac.h"

/**************************************************
 * Table access
 **************************************************/

/*
 * The id and offset registers start an access; the offset then advances by
 * itself after each entry. The data register is selected again for every
 * entry. The receiver must not stall on a table while the host uses the port,
 * so every access runs with the stall logic frozen.
 */
static u16 b43_ac_table_begin(struct b43_wldev *dev, u16 id, u16 offset)
{
	u16 saved = b43_ac_freeze(dev);

	b43_phy_write(dev, B43_PHY_AC_TABLE_ID, id);
	b43_phy_write(dev, B43_PHY_AC_TABLE_OFFSET, offset);
	return saved;
}

void b43_ac_table_write8(struct b43_wldev *dev, u16 id, u16 offset,
			 const u8 *data, unsigned int count)
{
	u16 saved = b43_ac_table_begin(dev, id, offset);

	while (count--)
		b43_phy_write(dev, B43_PHY_AC_TABLE_DATA1, *data++);
	b43_ac_unfreeze(dev, saved);
}

void b43_ac_table_write16(struct b43_wldev *dev, u16 id, u16 offset,
			  const u16 *data, unsigned int count)
{
	u16 saved = b43_ac_table_begin(dev, id, offset);

	while (count--)
		b43_phy_write(dev, B43_PHY_AC_TABLE_DATA1, *data++);
	b43_ac_unfreeze(dev, saved);
}

/* Writing the low half commits the entry, so the high half goes first. */
static void b43_ac_table_put32(struct b43_wldev *dev, u32 val)
{
	b43_phy_write(dev, B43_PHY_AC_TABLE_DATA2, val >> 16);
	b43_phy_write(dev, B43_PHY_AC_TABLE_DATA1, val & 0xffff);
}

void b43_ac_table_write32(struct b43_wldev *dev, u16 id, u16 offset,
			  const u32 *data, unsigned int count)
{
	u16 saved = b43_ac_table_begin(dev, id, offset);

	while (count--)
		b43_ac_table_put32(dev, *data++);
	b43_ac_unfreeze(dev, saved);
}

/*
 * Unlike anywhere else, the three words of an entry must follow each other
 * without selecting the data register again in between.
 */
void b43_ac_table_write48(struct b43_wldev *dev, u16 id, u16 offset,
			  const u16 (*data)[3], unsigned int count)
{
	u16 saved = b43_ac_table_begin(dev, id, offset);

	for (; count--; data++) {
		b43_write16f(dev, B43_MMIO_PHY_CONTROL, B43_PHY_AC_TABLE_DATA3);
		b43_write16(dev, B43_MMIO_PHY_DATA, (*data)[0]);
		b43_write16(dev, B43_MMIO_PHY_DATA, (*data)[1]);
		b43_write16(dev, B43_MMIO_PHY_DATA, (*data)[2]);
	}
	b43_ac_unfreeze(dev, saved);
}

/* Zero the first entries of a table of 8 or 16 bit entries */
void b43_ac_table_zero16(struct b43_wldev *dev, u16 id, unsigned int count)
{
	u16 saved = b43_ac_table_begin(dev, id, 0);

	while (count--)
		b43_phy_write(dev, B43_PHY_AC_TABLE_DATA1, 0);
	b43_ac_unfreeze(dev, saved);
}

void b43_ac_table_zero32(struct b43_wldev *dev, u16 id, unsigned int count)
{
	u16 saved = b43_ac_table_begin(dev, id, 0);

	while (count--)
		b43_ac_table_put32(dev, 0);
	b43_ac_unfreeze(dev, saved);
}

void b43_ac_table_read8(struct b43_wldev *dev, u16 id, u16 offset, u8 *data,
			unsigned int count)
{
	u16 saved = b43_ac_table_begin(dev, id, offset);

	while (count--)
		*data++ = b43_phy_read(dev, B43_PHY_AC_TABLE_DATA1) & 0xff;
	b43_ac_unfreeze(dev, saved);
}

/* Set a single entry of 8 or 16 bits */
void b43_ac_table_set(struct b43_wldev *dev, u16 id, u16 offset, u16 val)
{
	b43_ac_table_write16(dev, id, offset, &val, 1);
}

/* In a 16 bit entry, the bits in mask take the value val */
void b43_ac_table_field(struct b43_wldev *dev, u16 id, u16 offset, u16 mask,
			u16 val)
{
	u16 saved = b43_ac_table_begin(dev, id, offset);
	u16 old = b43_phy_read(dev, B43_PHY_AC_TABLE_DATA1);

	/* reading moved the offset on */
	b43_phy_write(dev, B43_PHY_AC_TABLE_OFFSET, offset);
	b43_phy_write(dev, B43_PHY_AC_TABLE_DATA1, (old & ~mask) | val);
	b43_ac_unfreeze(dev, saved);
}

/**************************************************
 * Tables file
 *
 * All fields are big-endian:
 *
 *	header	u8 't', u8 version, u8 pad[2], u32 number of records
 *	record	char name[8] (NUL padded), u32 count, u32 width (1, 2 or 4),
 *		count elements of width bytes, padding to 4 bytes
 **************************************************/

#define B43_AC_FILE_MAGIC	't'
#define B43_AC_FILE_VERSION	1
#define B43_AC_FILE_HDR_LEN	8
#define B43_AC_FILE_REC_LEN	16
#define B43_AC_FILE_NAME_LEN	8

#define B43_AC_TUNING_WORDS	(sizeof(struct b43_ac_tuning) / sizeof(u16))

static const struct {
	char name[B43_AC_FILE_NAME_LEN];
	u8 width;
	u16 count;		/* 0: any number of register/value pairs */
} b43_ac_file_tables[B43_AC_DATA_COUNT] = {
	[B43_AC_DATA_MCS]		= { "mcs",     2, 128 },
	[B43_AC_DATA_TX_EVM]		= { "txevm",   1, 38 },
	[B43_AC_DATA_PHASE_TRACK]	= { "phtrack", 4, 22 },
	[B43_AC_DATA_PREDIST_EPS]	= { "papdeps", 4, 64 },
	[B43_AC_DATA_PREDIST_SCALE]	= { "papdscl", 4, 64 },
	[B43_AC_DATA_TX_GAIN_2G] = { "gain2g", 2, B43_AC_TX_GAIN_ENTRIES * 3 },
	[B43_AC_DATA_TX_GAIN_5G] = { "gain5g", 2, B43_AC_TX_GAIN_ENTRIES * 3 },
	[B43_AC_DATA_TUNING_R3]		= { "chan3", 2,
				B43_AC_TUNING_ROWS * B43_AC_TUNING_WORDS },
	[B43_AC_DATA_TUNING_R4]		= { "chan4", 2,
				B43_AC_TUNING_ROWS * B43_AC_TUNING_WORDS },
	[B43_AC_DATA_RADIO_INIT_R3]	= { "pref3",   2, 0 },
	[B43_AC_DATA_RADIO_INIT_R4]	= { "pref4",   2, 0 },
};

static int b43_ac_file_find(const u8 *name)
{
	int i;

	for (i = 0; i < B43_AC_DATA_COUNT; i++) {
		if (!memcmp(name, b43_ac_file_tables[i].name,
			    B43_AC_FILE_NAME_LEN))
			return i;
	}
	return -1;
}

static void b43_ac_file_decode(void *dst, const u8 *src, u32 count, u32 width)
{
	u32 i;

	switch (width) {
	case 1:
		memcpy(dst, src, count);
		break;
	case 2:
		for (i = 0; i < count; i++)
			((u16 *)dst)[i] = get_unaligned_be16(src + i * 2);
		break;
	case 4:
		for (i = 0; i < count; i++)
			((u32 *)dst)[i] = get_unaligned_be32(src + i * 4);
		break;
	}
}

/* The frequencies end up as divisors: keep them in the radio's range. */
static bool b43_ac_tuning_valid(const struct b43_ac_tuning *tuning)
{
	int i;

	for (i = 0; i < B43_AC_TUNING_ROWS; i++) {
		if (tuning[i].freq < 2400 || tuning[i].freq > 6000)
			return false;
	}
	return true;
}

static int b43_ac_file_parse(struct b43_ac_data *ad, const u8 *file, size_t len)
{
	size_t pos = B43_AC_FILE_HDR_LEN;
	u32 records;
	int id;

	if (len < B43_AC_FILE_HDR_LEN || file[0] != B43_AC_FILE_MAGIC ||
	    file[1] != B43_AC_FILE_VERSION)
		return -EINVAL;

	for (records = get_unaligned_be32(file + 4); records; records--) {
		const u8 *rec = file + pos;
		u32 count, width;
		size_t size;
		u8 *dst;

		if (len - pos < B43_AC_FILE_REC_LEN)
			return -EINVAL;
		count = get_unaligned_be32(rec + 8);
		width = get_unaligned_be32(rec + 12);
		pos += B43_AC_FILE_REC_LEN;

		if (width != 1 && width != 2 && width != 4)
			return -EINVAL;
		if (count > (len - pos) / width)
			return -EINVAL;
		size = ((size_t)count * width + 3) & ~(size_t)3;
		if (size > len - pos)
			return -EINVAL;

		/*
		 * Records are multiples of four bytes long, so the same place
		 * in the copy is aligned for every width.
		 */
		dst = (u8 *)ad->buf + pos;
		pos += size;

		id = b43_ac_file_find(rec);
		if (id < 0)
			continue;
		if (ad->table[id] || width != b43_ac_file_tables[id].width)
			return -EINVAL;
		if (b43_ac_file_tables[id].count ?
		    count != b43_ac_file_tables[id].count : count % 2)
			return -EINVAL;

		b43_ac_file_decode(dst, rec + B43_AC_FILE_REC_LEN, count,
				   width);
		ad->table[id] = dst;
		ad->count[id] = count;
	}

	for (id = 0; id < B43_AC_DATA_COUNT; id++) {
		if (!ad->table[id])
			return -EINVAL;
	}
	if (!b43_ac_tuning_valid(ad->table[B43_AC_DATA_TUNING_R3]) ||
	    !b43_ac_tuning_valid(ad->table[B43_AC_DATA_TUNING_R4]))
		return -EINVAL;

	return 0;
}

/*
 * Take a decoded copy of the tables file. It replaces an earlier one only if
 * the new file is good.
 */
int b43_ac_tables_load(struct b43_wldev *dev, const void *data, size_t len)
{
	struct b43_phy_ac *ac = dev->phy.ac;
	struct b43_ac_data *ad;
	int err;

	ad = kzalloc(sizeof(*ad) + len, GFP_KERNEL);
	if (!ad)
		return -ENOMEM;

	err = b43_ac_file_parse(ad, data, len);
	if (err) {
		b43err(dev->wl, "AC-PHY tables file is damaged\n");
		kfree(ad);
		return err;
	}

	/* the row of the current channel goes with the old copy */
	ac->chan.tuning = NULL;
	kfree(ac->data);
	ac->data = ad;
	return 0;
}
